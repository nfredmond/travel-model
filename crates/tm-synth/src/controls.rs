//! Control totals by zone (block group) and, where a table has no
//! block-group estimates, by tract.
//!
//! Zones are census block groups. Tract zones are not supported yet.
//!
//! | Controls | Source | Level |
//! |---|---|---|
//! | Households | ACS B11001 total | block group |
//! | Household size 1, 2, 3, 4, 5, 6, 7+ | ACS B11016 | block group |
//! | Household type: married couple, other family, nonfamily | ACS B11001 | block group |
//! | Household income, four groups | ACS B19001 | block group |
//! | Households by workers at work 0, 1, 2, 3+ | ACS B08202 | tract when the release has no block-group rows |
//! | Persons by age 0-4, 5-19, 20-44, 45-64, 65+ | ACS B01001 | block group |
//! | Noninstitutional group quarters residents: college, military, other | 2020 Census P5 | block group |
//!
//! Importance weights follow MTC's Travel Model One PopulationSim controls
//! (`bay_area/hh_gq/configs_TM1/controls.csv`, BayAreaMetro/populationsim at
//! `6d47afb1`) where MTC has the same control. Household type, which MTC does
//! not control, and the size classes MTC folds into "4 or more" get the
//! household-size weight.
//!
//! # Household size and population are made to agree first
//!
//! MTC controls households of "4 or more" persons as one class beside
//! persons by age. Its inputs agree with each other. ACS tables do not: the
//! population table (B01001) uses person weights and the household size
//! table (B11016) uses household weights, and in a block group the two can
//! differ by tens of percent. With an open-ended top class the balancer
//! settled every difference by adding very large households (Nevada County,
//! California: 1,071 households of 7 or more persons against 309 in
//! B11016). So [`build_controls`] controls every size class B11016 has and
//! then makes the two tables agree before anything is balanced
//! ([`Reconcile`]).
//!
//! # Group quarters
//!
//! Noninstitutional residents come from the 2020 Census by block group and
//! type, scaled by the tract's ACS group quarters population, with the
//! ratio held between [`GQ_TRACT_RATIO_MIN`] and [`GQ_TRACT_RATIO_MAX`].
//! Institutional residents, whom the model leaves out, are taken out of the
//! age groups they belong to, scaled by the same ratio.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::Notice;
use tm_data::acs::{AcsData, AcsLevel, AcsTable, AcsValue};
use tm_data::pl94::GroupQuarters2020;
use tm_data::puma::TractPuma;

use crate::error::{Result, SynthError, info, warning};
use crate::recode::GqType;
use crate::seed::{Seed, SeedPerson, SeedUnit, UnitKind};

/// Geography a control is stated for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level {
    BlockGroup,
    Tract,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::BlockGroup => "block group",
            Level::Tract => "tract",
        }
    }
}

/// Household type as the ACS tabulates it (B11001).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HhType {
    /// PUMS `HHT` 1.
    MarriedCouple,
    /// `HHT` 2 or 3.
    OtherFamily,
    /// `HHT` 4 to 7.
    Nonfamily,
}

/// What a seed unit contributes to a control.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Incidence {
    /// 1 for a household (not group quarters).
    Households,
    /// 1 for a group quarters unit of this type.
    GroupQuarters(GqType),
    /// 1 for a household of `min..=max` persons.
    HouseholdSize {
        min: u32,
        max: u32,
    },
    HouseholdType(HhType),
    /// 1 for a household with income in `[lo, hi)`, in ACS dollars. The
    /// lower break belongs to the group, as in B19001 ("$50,000 to
    /// $59,999").
    Income {
        lo: f64,
        hi: f64,
    },
    /// 1 for a household with `min..=max` persons at work in the reference
    /// week (PUMS `ESR` 1 or 4), the worker definition table B08202 uses.
    /// This is not the model's `workers` column, which counts all employed
    /// persons.
    WorkersAtWork {
        min: u32,
        max: u32,
    },
    /// The number of persons aged `min..=max` (households and group quarters).
    PersonsAge {
        min: u32,
        max: u32,
    },
}

impl Incidence {
    /// The unit's incidence (a whole number).
    pub fn value(&self, u: &SeedUnit, persons: &[SeedPerson]) -> u16 {
        let hh = u.kind == UnitKind::Household;
        let b = |c: bool| u16::from(c);
        match *self {
            Incidence::Households => b(hh),
            Incidence::GroupQuarters(t) => b(u.kind == UnitKind::GroupQuarters(t)),
            Incidence::HouseholdSize { min, max } => b(hh && (min..=max).contains(&u.size)),
            Incidence::HouseholdType(t) => b(hh
                && match t {
                    HhType::MarriedCouple => u.hht == 1,
                    HhType::OtherFamily => matches!(u.hht, 2 | 3),
                    HhType::Nonfamily => (4..=7).contains(&u.hht),
                }),
            Incidence::Income { lo, hi } => b(hh && u.income_acs >= lo && u.income_acs < hi),
            Incidence::WorkersAtWork { min, max } => {
                b(hh && (min..=max).contains(&u.workers_at_work))
            }
            Incidence::PersonsAge { min, max } => persons
                .iter()
                .filter(|p| (min..=max).contains(&p.age))
                .count() as u16,
        }
    }
}

/// One control.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlSpec {
    /// Short name, for example `hh_size_2`.
    pub name: String,
    /// Plain-language label.
    pub label: String,
    pub level: Level,
    /// Balancing importance (PopulationSim's `importance`).
    pub importance: f64,
    pub incidence: Incidence,
    /// Source table and release, for example `ACS 2020 to 2024 B11016`.
    pub source: String,
}

/// A zone and where it sits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneInfo {
    /// Position in the caller's zone list.
    pub index: usize,
    /// 12-digit block-group GEOID.
    pub geoid: String,
    /// 11-digit tract GEOID.
    pub tract: String,
    pub state: String,
    pub puma: String,
}

/// A published total kept beside the controls so the fit report can show the
/// synthetic population against it. Nothing is balanced to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    /// Short name, for example `hh_size_5_published`.
    pub name: String,
    pub label: String,
    pub source: String,
    pub incidence: Incidence,
    /// The published value for each zone, in zone order.
    pub zone_values: Vec<f64>,
}

/// How the household size table (B11016) and the population table (B01001)
/// are made to agree before balancing. They cannot both be kept: the first
/// accounts for a number of people, the second counts another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Reconcile {
    /// Keep the household population B01001 counts and adjust the size
    /// table to hold it (the default). In each county every size's share is
    /// multiplied by `exp(t x size)`, with the one `t` that makes the
    /// county's households hold the county's B01001 household population.
    /// Each block group keeps its household total.
    ///
    /// Why this side: at county level the ACS population is fixed to the
    /// Census Bureau's population estimates and has no sampling error,
    /// while every cell of B11016 is a sample estimate. In Nevada County,
    /// California (2020 to 2024 ACS), B01001 gives 2.349 persons per
    /// household and the 2020 Census counted 2.345; B11016 accounts for
    /// 2.28. The adjustment there moves each size class by less than its
    /// 90 percent margin of error.
    #[default]
    KeepPopulation,
    /// Keep the size table as published. The population then follows the
    /// table and falls short of (or exceeds) B01001 by the gap between the
    /// two, 2.9 percent in Nevada County.
    KeepSizeTable,
}

/// What reconciling did in one county.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountyReconciliation {
    /// 5-digit county GEOID.
    pub county: String,
    /// People in households by B01001: everyone, less group quarters.
    pub population_table_persons: f64,
    /// People the published size table accounts for.
    pub size_table_persons: f64,
    /// The `t` in `exp(t x size)`; 0 when the size table is kept.
    pub tilt: f64,
    /// True when `t` stopped at [`TILT_LIMIT`] and the tables still differ.
    pub at_limit: bool,
    /// Households by size (1 to 6, then 7 or more) as published.
    pub published: [f64; 7],
    /// Households by size as controlled.
    pub controlled: [f64; 7],
    /// People the controlled size table accounts for.
    pub controlled_persons: f64,
    /// For each size, whether the change is inside the county's ACS 90
    /// percent margin of error; `None` when the county row has no margin.
    pub inside_margin: [Option<bool>; 7],
}

/// Every control's target by zone and by tract.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Controls {
    pub specs: Vec<ControlSpec>,
    pub zones: Vec<ZoneInfo>,
    /// `[zone][spec]`; zero for tract-level specs.
    pub zone_targets: Vec<Vec<f64>>,
    /// Tract GEOID to `[spec]`; zero for block-group specs.
    pub tract_targets: BTreeMap<String, Vec<f64>>,
    /// Index of the households control.
    pub households: usize,
    /// ACS release, for example `2020 to 2024`.
    pub acs_release: String,
    pub notices: Vec<Notice>,
    /// Published totals the fit report shows beside the result.
    #[serde(default)]
    pub references: Vec<Reference>,
    /// What reconciling household size with population did, by county.
    #[serde(default)]
    pub reconciliation: Vec<CountyReconciliation>,
}

impl Controls {
    pub fn spec_index(&self, name: &str) -> Option<usize> {
        self.specs.iter().position(|s| s.name == name)
    }

    /// Indices of group quarters controls.
    pub fn gq_specs(&self) -> Vec<usize> {
        (0..self.specs.len())
            .filter(|&c| matches!(self.specs[c].incidence, Incidence::GroupQuarters(_)))
            .collect()
    }
}

/// Lower bounds of B19001's 16 income brackets (columns 002 to 017), in
/// dollars. The first bracket ("Less than $10,000") includes losses.
pub const B19001_LOWER: [f64; 16] = [
    f64::NEG_INFINITY,
    10_000.0,
    15_000.0,
    20_000.0,
    25_000.0,
    30_000.0,
    35_000.0,
    40_000.0,
    45_000.0,
    50_000.0,
    60_000.0,
    75_000.0,
    100_000.0,
    125_000.0,
    150_000.0,
    200_000.0,
];

/// Household size classes: control name, label, smallest and largest size,
/// and the B11016 columns that hold the class (family, then nonfamily;
/// one-person households are nonfamily only).
pub const SIZE_CLASSES: [(&str, &str, u32, u32, &[u32]); 7] = [
    ("hh_size_1", "1-person households", 1, 1, &[10]),
    ("hh_size_2", "2-person households", 2, 2, &[3, 11]),
    ("hh_size_3", "3-person households", 3, 3, &[4, 12]),
    ("hh_size_4", "4-person households", 4, 4, &[5, 13]),
    ("hh_size_5", "5-person households", 5, 5, &[6, 14]),
    ("hh_size_6", "6-person households", 6, 6, &[7, 15]),
    (
        "hh_size_7_plus",
        "Households of 7 or more persons",
        7,
        u32::MAX,
        &[8, 16],
    ),
];

/// Age groups of the person controls: control name, label, youngest and
/// oldest age, and MTC's importance weight.
pub const AGE_GROUPS: [(&str, &str, u32, u32, f64); 5] = [
    ("age_00_04", "Persons aged 0 to 4", 0, 4, 10_000_000.0),
    ("age_05_19", "Persons aged 5 to 19", 5, 19, 100_000.0),
    ("age_20_44", "Persons aged 20 to 44", 20, 44, 100_000.0),
    ("age_45_64", "Persons aged 45 to 64", 45, 64, 100_001.0),
    (
        "age_65_plus",
        "Persons aged 65 and over",
        65,
        200,
        100_000.0,
    ),
];

/// Lowest ratio by which a tract's ACS group quarters population may scale
/// its 2020 Census counts. See [`GQ_TRACT_RATIO_MAX`].
pub const GQ_TRACT_RATIO_MIN: f64 = 0.5;

/// Highest ratio by which a tract's ACS group quarters population (B26001)
/// may scale its 2020 Census counts.
///
/// The bounds are this program's judgment. A tract ratio carries real
/// information where the count is large: the tract with the University of
/// Vermont's dormitories had 5,468 residents in the 2020 Census and 6,604
/// (margin 172) in the 2020 to 2024 ACS, where one county ratio, as MTC
/// uses, would give 5,947. Where the count is small the tract estimate
/// swings: unbounded ratios ran from 0.01 to 2.06 in Chittenden County,
/// Vermont, and from 0.00 to 11.00 in Nevada County, California. In
/// Chittenden County the five tracts outside 0.5 to 2.0 held 260 of the
/// county's 9,866 group quarters residents in 2020.
pub const GQ_TRACT_RATIO_MAX: f64 = 2.0;

/// Largest `t` (in absolute value) the size table may be adjusted by. At
/// 0.25 a seven-person household's share is multiplied by 4.5 relative to a
/// one-person household's. Past that the two tables disagree by more than an
/// adjustment should hide, and the planner is warned instead.
pub const TILT_LIMIT: f64 = 0.25;

/// An income break converted to ACS dollars and moved to the nearest B19001
/// bracket boundary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IncomeBreak {
    /// The model's break, in year-2000 dollars.
    pub model_2000: f64,
    /// The same amount in ACS dollars.
    pub exact_acs: f64,
    /// The nearest B19001 bracket boundary, used as the control's break.
    pub snapped_acs: f64,
}

/// Converts the model's income segment breaks (year-2000 dollars) to ACS
/// dollars with `factor` and snaps each to the nearest B19001 boundary
/// (ties go to the lower one). Breaks that snap to the same boundary merge.
pub fn income_breaks(model_2000: &[f64], factor: f64) -> Vec<IncomeBreak> {
    let mut out: Vec<IncomeBreak> = Vec::new();
    for &m in model_2000 {
        let exact = m * factor;
        let mut best = B19001_LOWER[1];
        for &b in &B19001_LOWER[1..] {
            if (b - exact).abs() < (best - exact).abs() {
                best = b;
            }
        }
        if out.last().is_none_or(|l| l.snapped_acs < best) {
            out.push(IncomeBreak {
                model_2000: m,
                exact_acs: exact,
                snapped_acs: best,
            });
        }
    }
    out
}

/// What [`build_controls`] needs.
pub struct ControlInputs<'a> {
    /// Block-group GEOIDs, in the caller's zone order.
    pub zones: &'a [String],
    /// Tables B11001, B11016, B19001, B01001 (and B08202 if published) with
    /// block-group rows.
    pub acs: &'a AcsData,
    /// Tables with tract rows, for those without block-group estimates.
    pub acs_tracts: Option<&'a AcsData>,
    /// 2020 Census P5 by block group.
    pub group_quarters: Option<&'a GroupQuarters2020>,
    /// Whether noninstitutional group quarters residents are synthesized.
    pub include_gq: bool,
    pub tract_puma: &'a TractPuma,
    /// Income breaks in ACS dollars (from [`income_breaks`]).
    pub income_breaks_acs: &'a [IncomeBreak],
    /// The seed records, for the mean size of households of 7 or more
    /// persons in each PUMA (B11016 does not say how large they are).
    pub seed: &'a Seed,
    /// Which table gives way where household size and population disagree.
    pub reconcile: Reconcile,
}

fn est(t: &AcsTable, geo_id: &str, col: &str) -> Result<f64> {
    match t.estimate(geo_id, col) {
        Some(AcsValue::Int(v)) if *v >= 0 => Ok(*v as f64),
        Some(other) => Err(SynthError::Invalid(format!(
            "ACS table {} has no usable estimate for {col} in {geo_id} ({other:?})",
            t.table_id
        ))),
        None => Err(SynthError::Invalid(format!(
            "ACS table {} has no row for {geo_id}",
            t.table_id
        ))),
    }
}

fn sum_cols(t: &AcsTable, geo_id: &str, cols: &[String]) -> Result<f64> {
    let mut s = 0.0;
    for c in cols {
        s += est(t, geo_id, c)?;
    }
    Ok(s)
}

fn cols(table: &str, nums: impl IntoIterator<Item = u32>) -> Vec<String> {
    nums.into_iter()
        .map(|n| format!("{table}_{n:03}"))
        .collect()
}

/// The published margin of error of a cell, when it is a plain number.
fn margin(t: &AcsTable, geo_id: &str, col: &str) -> Option<f64> {
    let c = t.column(col)?;
    match t.row(geo_id)?.moes.get(c)? {
        AcsValue::Int(v) if *v >= 0 => Some(*v as f64),
        _ => None,
    }
}

/// The Census Bureau's code in a margin-of-error cell for an estimate that
/// is controlled and so has no sampling error (shown as `*****` in its
/// tables).
const MOE_CONTROLLED: i64 = -555_555_555;

/// B01001 columns (male and female) for ages `min..=max`. The bins of
/// B01001 lines 3 to 25 (male) and 27 to 49 (female).
fn b01001_cols(min: u32, max: u32) -> Vec<String> {
    const BINS: [(u32, u32); 23] = [
        (0, 4),
        (5, 9),
        (10, 14),
        (15, 17),
        (18, 19),
        (20, 20),
        (21, 21),
        (22, 24),
        (25, 29),
        (30, 34),
        (35, 39),
        (40, 44),
        (45, 49),
        (50, 54),
        (55, 59),
        (60, 61),
        (62, 64),
        (65, 66),
        (67, 69),
        (70, 74),
        (75, 79),
        (80, 84),
        (85, 200),
    ];
    let mut out = Vec::new();
    for (i, &(lo, hi)) in BINS.iter().enumerate() {
        if lo >= min && hi <= max {
            out.push(format!("B01001_{:03}", 3 + i));
            out.push(format!("B01001_{:03}", 27 + i));
        }
    }
    out
}

fn table<'a>(d: &'a AcsData, id: &str) -> Result<&'a AcsTable> {
    d.table(id)
        .ok_or_else(|| SynthError::Invalid(format!("ACS table {id} was not fetched")))
}

/// Takes `amount` people out of the age groups in proportion to `weights`
/// (which need not add to 1), never taking a group below zero. What a group
/// cannot give is taken from the other groups in proportion to what they
/// still hold. Returns `(spilled, unplaced)`: the people who came from a
/// group other than the ones `weights` named, and the people who could not
/// be taken out at all because the block group has too few.
fn remove_from_ages(ages: &mut [f64; 5], amount: f64, weights: &[f64; 5]) -> (f64, f64) {
    if amount <= 0.0 {
        return (0.0, 0.0);
    }
    let wsum: f64 = weights.iter().sum();
    let mut left = amount;
    if wsum > 0.0 {
        for k in 0..5 {
            let take = (amount * weights[k] / wsum).min(ages[k]);
            ages[k] -= take;
            left -= take;
        }
    }
    let spilled = left.max(0.0);
    if spilled <= 1e-9 {
        return (0.0, 0.0);
    }
    let rest: f64 = ages.iter().sum();
    if rest <= 0.0 {
        return (0.0, spilled);
    }
    let take_all = spilled.min(rest);
    for a in ages.iter_mut() {
        *a -= take_all * *a / rest;
    }
    (take_all, spilled - take_all)
}

/// A size table with every share multiplied by `exp(theta x size)` and the
/// household total kept, and the people it accounts for. `sizes` holds the
/// persons per household of each class (1 to 6, then the mean of 7 or more).
fn tilted(n: &[f64; 7], sizes: &[f64; 7], theta: f64) -> ([f64; 7], f64) {
    let hh: f64 = n.iter().sum();
    let mut w = [0.0; 7];
    let mut den = 0.0;
    for k in 0..7 {
        w[k] = n[k] * tm_core::math::exp(theta * sizes[k]);
        den += w[k];
    }
    if hh <= 0.0 || den <= 0.0 {
        let persons = (0..7).map(|k| n[k] * sizes[k]).sum();
        return (*n, persons);
    }
    let mut persons = 0.0;
    for k in 0..7 {
        w[k] *= hh / den;
        persons += w[k] * sizes[k];
    }
    (w, persons)
}

/// The `theta` at which the zones' tilted size tables account for `want`
/// people, by bisection, and whether it stopped at [`TILT_LIMIT`]. The
/// people a tilted table accounts for rise with `theta`.
fn solve_tilt(zones: &[([f64; 7], [f64; 7])], want: f64) -> (f64, bool) {
    let persons = |theta: f64| -> f64 { zones.iter().map(|(n, s)| tilted(n, s, theta).1).sum() };
    if persons(-TILT_LIMIT) >= want {
        return (-TILT_LIMIT, true);
    }
    if persons(TILT_LIMIT) <= want {
        return (TILT_LIMIT, true);
    }
    let (mut lo, mut hi) = (-TILT_LIMIT, TILT_LIMIT);
    for _ in 0..100 {
        let mid = 0.5 * (lo + hi);
        if persons(mid) < want {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    (0.5 * (lo + hi), false)
}

/// Mean persons per household among seed households of 7 or more persons,
/// PUMS weighted, by `(state, PUMA)`, and over all the seed.
fn mean_size_7_plus(seed: &Seed) -> (BTreeMap<(String, String), f64>, Option<f64>) {
    let mut sums: BTreeMap<(String, String), (f64, f64)> = BTreeMap::new();
    let (mut w_all, mut p_all) = (0.0, 0.0);
    for u in &seed.units {
        if u.kind == UnitKind::Household && u.size >= 7 && u.weight > 0.0 {
            let e = sums.entry((u.state.clone(), u.puma.clone())).or_default();
            e.0 += u.weight;
            e.1 += u.weight * u.size as f64;
            w_all += u.weight;
            p_all += u.weight * u.size as f64;
        }
    }
    (
        sums.into_iter().map(|(k, (w, p))| (k, p / w)).collect(),
        (w_all > 0.0).then(|| p_all / w_all),
    )
}

fn money(v: f64) -> String {
    let s = format!("{:.0}", v);
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("${out}")
}

/// Refuses a zone that is not a census block group. Block groups are the
/// only zones this crate supports: every control is read by block group (or
/// by the tract a block group sits in). Tract zones, which the plan names
/// for large regions, are not supported yet.
pub fn check_zone_geoid(position: usize, geoid: &str) -> Result<()> {
    if geoid.len() != 12 || !geoid.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SynthError::Invalid(format!(
            "zone {position} ({geoid:?}) is not a 12-digit block-group GEOID. Zones must be census block \
             groups; tract zones are not supported yet"
        )));
    }
    Ok(())
}

/// Builds every control for every zone.
pub fn build_controls(inp: &ControlInputs<'_>) -> Result<Controls> {
    let release = inp.acs.vintage.describe();
    let acs_src = |t: &str| format!("ACS {release} 5-year, table {t}");
    let mut notices = Vec::new();

    // Zones and their PUMAs.
    let mut zones = Vec::with_capacity(inp.zones.len());
    for (i, g) in inp.zones.iter().enumerate() {
        check_zone_geoid(i, g)?;
        let puma = inp.tract_puma.puma_of_block_group(g).ok_or_else(|| {
            SynthError::Invalid(format!(
                "block group {g} is not in a tract of the region in the 2020 tract to PUMA file"
            ))
        })?;
        zones.push(ZoneInfo {
            index: i,
            geoid: g.clone(),
            tract: g[..11].to_string(),
            state: g[..2].to_string(),
            puma: puma.to_string(),
        });
    }
    {
        let mut seen: Vec<&str> = inp.zones.iter().map(String::as_str).collect();
        seen.sort_unstable();
        if let Some(w) = seen.windows(2).find(|w| w[0] == w[1]) {
            return Err(SynthError::Invalid(format!(
                "block group {} appears twice in the zone list",
                w[0]
            )));
        }
    }

    // Workers: block group if every zone has a B08202 row, else tract.
    let b08202_bg = inp.acs.table("B08202");
    let workers_at_bg = b08202_bg.is_some_and(|t| {
        zones
            .iter()
            .all(|z| t.row(&format!("1500000US{}", z.geoid)).is_some())
    });
    let workers_level = if workers_at_bg {
        Level::BlockGroup
    } else {
        Level::Tract
    };

    // Specs.
    let mut specs: Vec<ControlSpec> = Vec::new();
    let mut add = |name: &str, label: String, level, importance, incidence, source: String| {
        specs.push(ControlSpec {
            name: name.into(),
            label,
            level,
            importance,
            incidence,
            source,
        })
    };
    let bg = Level::BlockGroup;
    add(
        "households",
        "Households".into(),
        bg,
        10_000_000.0,
        Incidence::Households,
        acs_src("B11001"),
    );
    if inp.include_gq {
        for (n, t) in [
            ("gq_college", GqType::College),
            ("gq_military", GqType::Military),
            ("gq_other", GqType::OtherNoninstitutional),
        ] {
            add(
                n,
                format!("Residents of {}", t.label()),
                bg,
                10_000_000.0,
                Incidence::GroupQuarters(t),
                "2020 Census redistricting data (P.L. 94-171), table P5".into(),
            );
        }
    }
    for &(n, l, min, max, _) in &SIZE_CLASSES {
        add(
            n,
            l.into(),
            bg,
            100_000.0,
            Incidence::HouseholdSize { min, max },
            acs_src("B11016"),
        );
    }
    for (n, l, t) in [
        (
            "hh_married",
            "Married-couple households",
            HhType::MarriedCouple,
        ),
        (
            "hh_other_family",
            "Other family households",
            HhType::OtherFamily,
        ),
        ("hh_nonfamily", "Nonfamily households", HhType::Nonfamily),
    ] {
        add(
            n,
            l.into(),
            bg,
            100_000.0,
            Incidence::HouseholdType(t),
            acs_src("B11001"),
        );
    }
    let mut bounds: Vec<f64> = vec![f64::NEG_INFINITY];
    bounds.extend(inp.income_breaks_acs.iter().map(|b| b.snapped_acs));
    bounds.push(f64::INFINITY);
    for k in 0..bounds.len() - 1 {
        let (lo, hi) = (bounds[k], bounds[k + 1]);
        let label = if k == 0 && hi.is_infinite() {
            "Households of any income".to_string()
        } else if k == 0 {
            format!("Household income under {} (ACS dollars)", money(hi))
        } else if hi.is_infinite() {
            format!("Household income {} or more (ACS dollars)", money(lo))
        } else {
            format!(
                "Household income {} to under {} (ACS dollars)",
                money(lo),
                money(hi)
            )
        };
        add(
            &format!("hh_income_{}", k + 1),
            label,
            bg,
            1_000_000.0,
            Incidence::Income { lo, hi },
            acs_src("B19001"),
        );
    }
    for (n, l, min, max, imp) in [
        (
            "hh_workers_0",
            "Households with no worker at work",
            0,
            0,
            10_000.0,
        ),
        (
            "hh_workers_1",
            "Households with 1 worker at work",
            1,
            1,
            10_000.0,
        ),
        (
            "hh_workers_2",
            "Households with 2 workers at work",
            2,
            2,
            10_000.0,
        ),
        (
            "hh_workers_3_plus",
            "Households with 3 or more workers at work",
            3,
            u32::MAX,
            1_000_000.0,
        ),
    ] {
        add(
            n,
            l.into(),
            workers_level,
            imp,
            Incidence::WorkersAtWork { min, max },
            acs_src("B08202"),
        );
    }
    for &(n, l, min, max, imp) in &AGE_GROUPS {
        add(
            n,
            l.into(),
            bg,
            imp,
            Incidence::PersonsAge { min, max },
            acs_src("B01001"),
        );
    }
    let ns = specs.len();
    let idx = |name: &str| specs.iter().position(|s| s.name == name).expect("defined");
    let i_hh = idx("households");
    let size_idx: [usize; 7] = std::array::from_fn(|k| idx(SIZE_CLASSES[k].0));
    let age_idx: [usize; 5] = std::array::from_fn(|k| idx(AGE_GROUPS[k].0));
    let gq_idx: Option<[usize; 3]> = inp
        .include_gq
        .then(|| [idx("gq_college"), idx("gq_military"), idx("gq_other")]);

    // Group quarters: the ratio of the tract's ACS group quarters population
    // (B26001, all types) to its 2020 Census count, held between the bounds.
    // MTC scales decennial counts by one ACS ratio per county
    // (`create_baseyear_controls.py`, lines 1096-1111).
    struct TractGq {
        census_total: f64,
        census_noninstitutional: f64,
        acs_total: f64,
        raw: f64,
        used: f64,
    }
    let b26001 = inp.acs_tracts.and_then(|d| d.table("B26001"));
    let mut tract_gq: BTreeMap<String, TractGq> = BTreeMap::new();
    let mut gq_unplaced = 0.0;
    if let (Some(b), Some(pl)) = (b26001, inp.group_quarters) {
        let mut pl_tract: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
        for (g, r) in &pl.block_groups {
            let e = pl_tract.entry(&g[..11]).or_default();
            e.0 += r.gq_total;
            e.1 += r.noninstitutional;
        }
        let tracts: std::collections::BTreeSet<&str> =
            zones.iter().map(|z| z.tract.as_str()).collect();
        for t in tracts {
            let acs = est(b, &format!("1400000US{t}"), "B26001_001")?;
            let (pl_t, pl_non) = pl_tract.get(t).copied().unwrap_or((0, 0));
            if pl_t > 0 {
                let raw = acs / pl_t as f64;
                tract_gq.insert(
                    t.to_string(),
                    TractGq {
                        census_total: pl_t as f64,
                        census_noninstitutional: pl_non as f64,
                        acs_total: acs,
                        raw,
                        used: raw.clamp(GQ_TRACT_RATIO_MIN, GQ_TRACT_RATIO_MAX),
                    },
                );
            } else {
                gq_unplaced += acs;
            }
        }
    }
    let scaled_to_acs = b26001.is_some() && inp.group_quarters.is_some();
    // The ratio for a tract: 1 when the ACS table was not supplied (2020
    // counts as they are).
    let ratio_of = |tract: &str| -> f64 {
        if scaled_to_acs {
            tract_gq.get(tract).map_or(0.0, |t| t.used)
        } else {
            1.0
        }
    };

    // Zone targets.
    let b11001 = table(inp.acs, "B11001")?;
    let b11016 = table(inp.acs, "B11016")?;
    let b19001 = table(inp.acs, "B19001")?;
    let b01001 = table(inp.acs, "B01001")?;
    let income_cols: Vec<Vec<String>> = (0..bounds.len() - 1)
        .map(|k| {
            (0..16)
                .filter(|&j| B19001_LOWER[j] >= bounds[k] && B19001_LOWER[j] < bounds[k + 1])
                .map(|j| format!("B19001_{:03}", j + 2))
                .collect()
        })
        .collect();
    let mut zone_targets = vec![vec![0.0; ns]; zones.len()];
    let mut max_family_adjust: f64 = 0.0;
    // People taken out of the age controls: nursing, adult correctional,
    // juvenile, other institutional, then (group quarters switched off)
    // college, military, other noninstitutional.
    let mut removed = [0.0f64; 7];
    let (mut age_spilled, mut age_unplaced) = (0.0f64, 0.0f64);
    let mut gq_missing_zones = 0usize;
    for (zi, z) in zones.iter().enumerate() {
        let geo = format!("1500000US{}", z.geoid);
        let t = &mut zone_targets[zi];
        let hh = est(b11001, &geo, "B11001_001")?;
        t[i_hh] = hh;
        let mut family = |names: &[&str], raw: Vec<f64>| {
            let s: f64 = raw.iter().sum();
            for (n, v) in names.iter().zip(&raw) {
                t[idx(n)] = if s > 0.0 { v * hh / s } else { 0.0 };
            }
            if s > 0.0 && hh > 0.0 {
                max_family_adjust = max_family_adjust.max((hh / s - 1.0).abs());
            }
        };
        let size_names: Vec<&str> = SIZE_CLASSES.iter().map(|c| c.0).collect();
        let mut size_raw = Vec::with_capacity(7);
        for c in &SIZE_CLASSES {
            size_raw.push(sum_cols(
                b11016,
                &geo,
                &cols("B11016", c.4.iter().copied()),
            )?);
        }
        family(&size_names, size_raw);
        family(
            &["hh_married", "hh_other_family", "hh_nonfamily"],
            vec![
                est(b11001, &geo, "B11001_003")?,
                est(b11001, &geo, "B11001_004")?,
                est(b11001, &geo, "B11001_007")?,
            ],
        );
        let inc_names: Vec<String> = (1..bounds.len())
            .map(|k| format!("hh_income_{k}"))
            .collect();
        let inc_refs: Vec<&str> = inc_names.iter().map(String::as_str).collect();
        let mut inc = Vec::new();
        for c in &income_cols {
            inc.push(sum_cols(b19001, &geo, c)?);
        }
        family(&inc_refs, inc);
        if workers_level == Level::BlockGroup {
            let b = b08202_bg.expect("checked");
            family(
                &[
                    "hh_workers_0",
                    "hh_workers_1",
                    "hh_workers_2",
                    "hh_workers_3_plus",
                ],
                vec![
                    est(b, &geo, "B08202_002")?,
                    est(b, &geo, "B08202_003")?,
                    est(b, &geo, "B08202_004")?,
                    est(b, &geo, "B08202_005")?,
                ],
            );
        }

        // Persons by age as B01001 counts them (everyone), less the
        // residents the model leaves out, each taken from the ages it
        // belongs to: 2020 Census counts by type, scaled like the group
        // quarters controls.
        let mut ages = [0.0f64; 5];
        for (k, g) in AGE_GROUPS.iter().enumerate() {
            ages[k] = sum_cols(b01001, &geo, &b01001_cols(g.2, g.3))?;
        }
        let gq = inp
            .group_quarters
            .and_then(|g| g.block_groups.get(&z.geoid));
        let ratio = ratio_of(&z.tract);
        match gq {
            Some(r) => {
                let all_ages = |a: &[f64; 5]| *a;
                let adults = if ages[2] + ages[3] > 0.0 {
                    [0.0, 0.0, ages[2], ages[3], 0.0]
                } else {
                    [0.0, 0.0, 1.0, 0.0, 0.0]
                };
                let mut take = |ages: &mut [f64; 5], slot: usize, people: f64, w: [f64; 5]| {
                    let (spill, lost) = remove_from_ages(ages, people, &w);
                    removed[slot] += people - lost;
                    age_spilled += spill;
                    age_unplaced += lost;
                };
                take(
                    &mut ages,
                    0,
                    r.nursing as f64 * ratio,
                    [0.0, 0.0, 0.0, 0.0, 1.0],
                );
                take(&mut ages, 1, r.correctional as f64 * ratio, adults);
                take(
                    &mut ages,
                    2,
                    r.juvenile as f64 * ratio,
                    [0.0, 1.0, 0.0, 0.0, 0.0],
                );
                let w = all_ages(&ages);
                take(&mut ages, 3, r.other_institutional as f64 * ratio, w);
                if !inp.include_gq {
                    // College residents come from ages 18 to 24, which
                    // straddle two age groups: split by the block group's
                    // own counts aged 18 to 19 and 20 to 24.
                    let a18 = sum_cols(b01001, &geo, &b01001_cols(18, 19))?;
                    let a20 = sum_cols(b01001, &geo, &b01001_cols(20, 24))?;
                    let college = if a18 + a20 > 0.0 {
                        [0.0, a18, a20, 0.0, 0.0]
                    } else {
                        [0.0, 0.0, 1.0, 0.0, 0.0]
                    };
                    take(&mut ages, 4, r.college as f64 * ratio, college);
                    take(
                        &mut ages,
                        5,
                        r.military as f64 * ratio,
                        [0.0, 0.0, 1.0, 0.0, 0.0],
                    );
                    let w = all_ages(&ages);
                    take(&mut ages, 6, r.other_noninstitutional as f64 * ratio, w);
                }
            }
            None => gq_missing_zones += 1,
        }
        for k in 0..5 {
            t[age_idx[k]] = ages[k];
        }
        if let (Some(gi), Some(r)) = (gq_idx, gq) {
            t[gi[0]] = r.college as f64 * ratio;
            t[gi[1]] = r.military as f64 * ratio;
            t[gi[2]] = r.other_noninstitutional as f64 * ratio;
        }
    }

    // Household size and population, made to agree county by county.
    let (m7_by_puma, m7_all) = mean_size_7_plus(inp.seed);
    let m7_fallback = m7_all.unwrap_or(7.0);
    let sizes_of = |z: &ZoneInfo| -> [f64; 7] {
        let m7 = m7_by_puma
            .get(&(z.state.clone(), z.puma.clone()))
            .copied()
            .unwrap_or(m7_fallback);
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, m7]
    };
    let published_sizes: Vec<[f64; 7]> = zone_targets
        .iter()
        .map(|t| std::array::from_fn(|k| t[size_idx[k]]))
        .collect();
    let published_persons: Vec<f64> = zone_targets
        .iter()
        .map(|t| age_idx.iter().map(|&a| t[a]).sum())
        .collect();
    let gq_of = |t: &[f64]| -> f64 { gq_idx.map_or(0.0, |gi| gi.iter().map(|&g| t[g]).sum()) };
    let mut by_county: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (zi, z) in zones.iter().enumerate() {
        by_county
            .entry(z.geoid[..5].to_string())
            .or_default()
            .push(zi);
    }
    let mut reconciliation: Vec<CountyReconciliation> = Vec::new();
    let mut zones_without_ages = 0usize;
    let mut zones_moved_10 = 0usize;
    for (county, zs) in &by_county {
        let tables: Vec<([f64; 7], [f64; 7])> = zs
            .iter()
            .map(|&zi| (published_sizes[zi], sizes_of(&zones[zi])))
            .collect();
        let want: f64 = zs
            .iter()
            .map(|&zi| (published_persons[zi] - gq_of(&zone_targets[zi])).max(0.0))
            .sum();
        let table_persons: f64 = tables.iter().map(|(n, s)| tilted(n, s, 0.0).1).sum();
        let (tilt, at_limit) = match inp.reconcile {
            Reconcile::KeepSizeTable => (0.0, false),
            // Tables that already agree are left exactly as published.
            Reconcile::KeepPopulation if (table_persons - want).abs() <= 1e-9 * want => {
                (0.0, false)
            }
            Reconcile::KeepPopulation if table_persons > 0.0 && want > 0.0 => {
                solve_tilt(&tables, want)
            }
            Reconcile::KeepPopulation => (0.0, false),
        };
        // County age shares, for a block group with households and no
        // persons in B01001.
        let mut county_ages = [0.0f64; 5];
        for &zi in zs {
            for k in 0..5 {
                county_ages[k] += zone_targets[zi][age_idx[k]];
            }
        }
        let county_age_sum: f64 = county_ages.iter().sum();
        let mut published = [0.0f64; 7];
        let mut controlled = [0.0f64; 7];
        let mut controlled_persons = 0.0;
        for (j, &zi) in zs.iter().enumerate() {
            let (n, s) = &tables[j];
            let (adj, persons) = tilted(n, s, tilt);
            for k in 0..7 {
                published[k] += n[k];
                controlled[k] += adj[k];
                zone_targets[zi][size_idx[k]] = adj[k];
            }
            controlled_persons += persons;
            // The block group's age controls keep their shares and add to
            // the people its households hold plus its group quarters.
            let total = persons + gq_of(&zone_targets[zi]);
            let had = published_persons[zi];
            if had > 0.0 {
                let f = total / had;
                if (f - 1.0).abs() > 0.10 {
                    zones_moved_10 += 1;
                }
                for &a in &age_idx {
                    zone_targets[zi][a] *= f;
                }
            } else if total > 0.0 {
                zones_without_ages += 1;
                for k in 0..5 {
                    zone_targets[zi][age_idx[k]] = if county_age_sum > 0.0 {
                        total * county_ages[k] / county_age_sum
                    } else {
                        // No ages anywhere in the county: adults.
                        if k == 2 { total } else { 0.0 }
                    };
                }
            }
        }
        // Each change against the county's own margin of error.
        let county_geo = format!("0500000US{county}");
        let inside_margin: [Option<bool>; 7] = std::array::from_fn(|k| {
            let mut sq = 0.0;
            for c in SIZE_CLASSES[k].4 {
                let m = margin(b11016, &county_geo, &format!("B11016_{c:03}"))?;
                sq += m * m;
            }
            Some((controlled[k] - published[k]).abs() <= tm_core::math::sqrt(sq))
        });
        reconciliation.push(CountyReconciliation {
            county: county.clone(),
            population_table_persons: want,
            size_table_persons: table_persons,
            tilt,
            at_limit,
            published,
            controlled,
            controlled_persons,
            inside_margin,
        });
    }
    // What the fit report shows beside the result.
    let mut references: Vec<Reference> = Vec::new();
    if reconciliation.iter().any(|r| r.tilt != 0.0) {
        for (k, c) in SIZE_CLASSES.iter().enumerate() {
            references.push(Reference {
                name: format!("{}_published", c.0),
                label: format!(
                    "{} as B11016 publishes them (not a control: the size controls were adjusted to the \
                     population)",
                    c.1
                ),
                source: acs_src("B11016"),
                incidence: Incidence::HouseholdSize { min: c.2, max: c.3 },
                zone_values: published_sizes.iter().map(|n| n[k]).collect(),
            });
        }
    }
    references.push(Reference {
        name: "persons_published".into(),
        label:
            "Persons of all ages as B01001 counts them, less residents the model leaves out (not a \
                control: block-group totals follow households)"
                .into(),
        source: acs_src("B01001"),
        incidence: Incidence::PersonsAge {
            min: 0,
            max: u32::MAX,
        },
        zone_values: published_persons.clone(),
    });

    // Tract targets (workers), scaled to the zone households in each tract.
    let mut tract_targets: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for (zi, z) in zones.iter().enumerate() {
        tract_targets
            .entry(z.tract.clone())
            .or_insert_with(|| vec![0.0; ns])[i_hh] += zone_targets[zi][i_hh];
    }
    if workers_level == Level::Tract {
        let tr = inp
            .acs_tracts
            .ok_or_else(|| {
                SynthError::Invalid(
                    "ACS table B08202 has no block-group estimates and no tract estimates were supplied".into(),
                )
            })
            .and_then(|d| table(d, "B08202"))?;
        let mut max_adj: f64 = 0.0;
        for (tract, t) in tract_targets.iter_mut() {
            let geo = format!("1400000US{tract}");
            let raw = [
                est(tr, &geo, "B08202_002")?,
                est(tr, &geo, "B08202_003")?,
                est(tr, &geo, "B08202_004")?,
                est(tr, &geo, "B08202_005")?,
            ];
            let s: f64 = raw.iter().sum();
            let hh = t[i_hh];
            for (n, v) in [
                "hh_workers_0",
                "hh_workers_1",
                "hh_workers_2",
                "hh_workers_3_plus",
            ]
            .iter()
            .zip(raw)
            {
                t[idx(n)] = if s > 0.0 { v * hh / s } else { 0.0 };
            }
            if s > 0.0 && hh > 0.0 {
                max_adj = max_adj.max((hh / s - 1.0).abs());
            }
        }
        notices.push(info(format!(
            "Workers per household is controlled by census tract, not block group: ACS table B08202 has no \
             block-group estimates in the {release} release this run read. Tract counts of households by \
             workers were scaled to the households in each tract (largest change {:.1} percent). Workers \
             here are people at work in the reference week (PUMS ESR 1 or 4), the ACS journey-to-work \
             definition; the model's workers column counts all employed people (ESR 1, 2, 4, 5), as MTC's \
             does.",
            max_adj * 100.0
        )));
    }
    // Households at tract level are not a tract control.
    for t in tract_targets.values_mut() {
        t[i_hh] = 0.0;
    }

    // Notices about the controls.
    if max_family_adjust > 0.0 {
        notices.push(info(format!(
            "Household size, type, and income{} controls were scaled in each block group to the ACS household \
             total (B11001); the largest change was {:.2} percent.",
            if workers_level == Level::BlockGroup { ", and workers" } else { "" },
            max_family_adjust * 100.0
        )));
    }
    let breaks: Vec<String> = inp
        .income_breaks_acs
        .iter()
        .map(|b| {
            format!(
                "{} in 2000 dollars is {} in ACS dollars, controlled at {}",
                money(b.model_2000),
                money(b.exact_acs),
                money(b.snapped_acs)
            )
        })
        .collect();
    if !breaks.is_empty() {
        notices.push(info(format!(
            "Income controls use the ACS B19001 bracket boundaries nearest the model's income segment breaks: {}.",
            breaks.join("; ")
        )));
    }
    if inp.group_quarters.is_some() {
        let mut parts = vec![
            format!(
                "{:.0} nursing facility residents from ages 65 and over",
                removed[0]
            ),
            format!(
                "{:.0} residents of adult correctional facilities from ages 20 to 64 (split by the block \
                 group's own counts aged 20 to 44 and 45 to 64)",
                removed[1]
            ),
            format!(
                "{:.0} residents of juvenile facilities from ages 5 to 19",
                removed[2]
            ),
            format!(
                "{:.0} residents of other institutions from all ages in proportion",
                removed[3]
            ),
        ];
        if !inp.include_gq {
            parts.push(format!(
                "{:.0} residents of college housing from ages 5 to 19 and 20 to 44 (split by the block \
                 group's own counts aged 18 to 19 and 20 to 24)",
                removed[4]
            ));
            parts.push(format!(
                "{:.0} residents of military quarters from ages 20 to 44",
                removed[5]
            ));
            parts.push(format!(
                "{:.0} residents of other noninstitutional group quarters from all ages in proportion",
                removed[6]
            ));
        }
        let total: f64 = removed.iter().sum();
        let mut m = format!(
            "Persons-by-age controls start from ACS table B01001, which counts everyone, less the {:.0} \
             residents the model leaves out ({}), each taken from the ages they belong to: {}. Counts are \
             2020 Census (table P5) by block group and type{}. Neither file gives the ages of group quarters \
             residents by block group, so the ages are this program's assumption.",
            total,
            if inp.include_gq {
                "institutional group quarters"
            } else {
                "all group quarters"
            },
            parts.join("; "),
            if scaled_to_acs {
                ", scaled by the same tract ratios as the group quarters controls"
            } else {
                ", not scaled to the ACS years"
            }
        );
        if age_spilled >= 0.5 {
            m.push_str(&format!(
                " Where an age group had fewer people than the facilities hold, the rest came from the \
                 block group's other ages ({age_spilled:.0} persons)."
            ));
        }
        if age_unplaced >= 0.5 {
            m.push_str(&format!(
                " {age_unplaced:.0} could not be taken out because B01001 counts fewer people in the \
                 block group than its facilities hold."
            ));
        }
        notices.push(info(m));
    }
    if scaled_to_acs && inp.include_gq && !tract_gq.is_empty() {
        let lo = tract_gq
            .values()
            .map(|t| t.raw)
            .fold(f64::INFINITY, f64::min);
        let hi = tract_gq.values().map(|t| t.raw).fold(0.0, f64::max);
        let held: Vec<(&String, &TractGq)> =
            tract_gq.iter().filter(|(_, t)| t.used != t.raw).collect();
        let census: f64 = tract_gq.values().map(|t| t.census_noninstitutional).sum();
        let scaled: f64 = tract_gq
            .values()
            .map(|t| t.census_noninstitutional * t.used)
            .sum();
        let unbounded: f64 = tract_gq
            .values()
            .map(|t| t.census_noninstitutional * t.raw)
            .sum();
        // Largest changes in noninstitutional residents, by tract.
        let mut changes: Vec<(&String, &TractGq)> = tract_gq.iter().collect();
        changes.sort_by(|a, b| {
            let da = (a.1.census_noninstitutional * (a.1.used - 1.0)).abs();
            let db = (b.1.census_noninstitutional * (b.1.used - 1.0)).abs();
            db.total_cmp(&da).then(a.0.cmp(b.0))
        });
        let named: Vec<String> = changes
            .iter()
            .filter(|(_, t)| (t.census_noninstitutional * (t.used - 1.0)).abs() >= 0.5)
            .take(3)
            .map(|(g, t)| {
                format!(
                    "tract {g} from {:.0} to {:.0} (2020 Census {:.0} residents of all group quarters, ACS \
                     {:.0}, ratio {:.2}{})",
                    t.census_noninstitutional,
                    t.census_noninstitutional * t.used,
                    t.census_total,
                    t.acs_total,
                    t.used,
                    if t.used != t.raw {
                        format!(", held from {:.2}", t.raw)
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        let mut m = format!(
            "Noninstitutional group quarters controls start from the 2020 Census count by block group and \
             type ({census:.0} residents) and are scaled in each tract by the ratio of the ACS {release} \
             group quarters population (B26001, all types) to the 2020 Census count, giving {scaled:.0} \
             residents. The ratio is kept between {GQ_TRACT_RATIO_MIN:.1} and {GQ_TRACT_RATIO_MAX:.1}: unbounded \
             ratios ran from {lo:.2} to {hi:.2}, and {} of {} tracts with group quarters were held to a \
             bound (without the bounds the total would be {unbounded:.0}). The bounds are this program's \
             judgment, because ACS tract estimates of small group quarters populations swing widely; MTC \
             scales by one county ratio. Institutional residents are not modeled.",
            held.len(),
            tract_gq.len()
        );
        if !named.is_empty() {
            m.push_str(&format!(" Largest changes: {}.", named.join("; ")));
        }
        notices.push(info(m));
        for s in specs.iter_mut() {
            if matches!(s.incidence, Incidence::GroupQuarters(_)) {
                s.source = format!(
                    "2020 Census redistricting data (P.L. 94-171), table P5, scaled by tract to ACS {release} \
                     5-year, table B26001 (ratio kept between {GQ_TRACT_RATIO_MIN:.1} and {GQ_TRACT_RATIO_MAX:.1})"
                );
            }
        }
    } else if inp.include_gq && inp.group_quarters.is_some() && !scaled_to_acs {
        notices.push(warning(
            "Noninstitutional group quarters controls are the 2020 Census counts by block group and type, \
             not scaled to the ACS years: ACS table B26001 was not supplied."
                .to_string(),
        ));
    }
    if gq_unplaced > 0.0 && inp.include_gq {
        notices.push(warning(format!(
            "{gq_unplaced:.0} group quarters residents in the ACS (B26001) live in tracts that had none in the \
             2020 Census, so their type and block group are unknown and they are not in the population."
        )));
    }
    if gq_missing_zones > 0 {
        notices.push(warning(format!(
            "{gq_missing_zones} block groups have no row in the 2020 Census redistricting file; their group \
             quarters controls are zero and nothing was taken out of their age controls."
        )));
    }
    notices.push(reconciliation_notice(
        &reconciliation,
        inp.reconcile,
        &m7_by_puma,
        m7_all,
        b01001,
        zones_moved_10,
        zones.len(),
    ));
    if zones_without_ages > 0 {
        notices.push(warning(format!(
            "{zones_without_ages} block groups have households or group quarters residents but no persons in \
             ACS table B01001; their age controls use the county's age shares."
        )));
    }
    // The size controls say what was done to them.
    let adjusted = reconciliation.iter().any(|r| r.tilt != 0.0);
    for s in specs.iter_mut() {
        match s.incidence {
            Incidence::HouseholdSize { .. } if adjusted => {
                s.source = format!(
                    "{}, adjusted to the household population in table B01001",
                    s.source
                );
            }
            Incidence::PersonsAge { .. } => {
                s.source = format!(
                    "{} (age shares), less residents the model leaves out, scaled to the households and \
                     group quarters residents of each block group",
                    s.source
                );
            }
            _ => {}
        }
    }

    Ok(Controls {
        specs,
        zones,
        zone_targets,
        tract_targets,
        households: i_hh,
        acs_release: release,
        notices,
        references,
        reconciliation,
    })
}

/// The notice that tells the planner the two ACS tables disagreed and which
/// one gave way.
fn reconciliation_notice(
    rec: &[CountyReconciliation],
    mode: Reconcile,
    m7_by_puma: &BTreeMap<(String, String), f64>,
    m7_all: Option<f64>,
    b01001: &AcsTable,
    zones_moved_10: usize,
    n_zones: usize,
) -> Notice {
    let want: f64 = rec.iter().map(|r| r.population_table_persons).sum();
    let table: f64 = rec.iter().map(|r| r.size_table_persons).sum();
    let held: f64 = rec.iter().map(|r| r.controlled_persons).sum();
    let pct = |a: f64, b: f64| if b > 0.0 { (a / b - 1.0) * 100.0 } else { 0.0 };
    let gap = pct(table, want);
    let mut m = format!(
        "Household size and population: ACS table B01001 counts {want:.0} people in the region's households \
         (everyone, less group quarters residents). The household size table (B11016) accounts for \
         {table:.0}, {:.1} percent {}. The two tables use different weights, so they need not agree.",
        gap.abs(),
        if gap < 0.0 { "fewer" } else { "more" }
    );
    let controlled_counties = rec
        .iter()
        .filter(|r| {
            matches!(
                b01001
                    .row(&format!("0500000US{}", r.county))
                    .and_then(|row| b01001.column("B01001_001").and_then(|c| row.moes.get(c))),
                Some(AcsValue::Int(MOE_CONTROLLED))
            )
        })
        .count();
    let mut published = [0.0f64; 7];
    let mut controlled = [0.0f64; 7];
    for r in rec {
        for k in 0..7 {
            published[k] += r.published[k];
            controlled[k] += r.controlled[k];
        }
    }
    match mode {
        Reconcile::KeepPopulation => {
            let changes: Vec<String> = (0..7)
                // Rounded first, then + 0.0, so a change that rounds to zero prints
                // as "+0.0", never "-0.0".
                .map(|k| {
                    format!(
                        "{:+.1}",
                        (pct(controlled[k], published[k]) * 10.0).round() / 10.0 + 0.0
                    )
                })
                .collect();
            let tilts: Vec<String> = rec
                .iter()
                .map(|r| format!("{} in county {}", fmt_tilt(r.tilt), r.county))
                .collect();
            m.push_str(&format!(
                " The size controls were adjusted to hold the B01001 population: in every block group each \
                 size's share of households was multiplied by exp(t x size), with one t per county ({}), \
                 and the block group's household total was kept. Region-wide the controls for households \
                 of 1, 2, 3, 4, 5, 6, and 7 or more persons changed by {} percent, and now account for \
                 {held:.0} people.",
                tilts.join(", "),
                changes.join(", ")
            ));
            if controlled_counties == rec.len() && !rec.is_empty() {
                m.push_str(
                    " B01001's county totals are fixed to the Census Bureau's population estimates and \
                     carry no sampling error; every cell of B11016 is a sample estimate.",
                );
            }
            let known: Vec<bool> = rec
                .iter()
                .flat_map(|r| r.inside_margin.iter().flatten().copied())
                .collect();
            let outside = known.iter().filter(|b| !**b).count();
            if !known.is_empty() {
                if outside == 0 {
                    m.push_str(
                        " Every change is inside the ACS 90 percent margin of error for its county and size.",
                    );
                } else {
                    m.push_str(&format!(
                        " {outside} of {} county-by-size changes are outside the ACS 90 percent margin of \
                         error.",
                        known.len()
                    ));
                }
            }
        }
        Reconcile::KeepSizeTable => {
            m.push_str(&format!(
                " The size table is kept as published (a setting), so the population follows it and is \
                 {:.1} percent {} B01001.",
                gap.abs(),
                if gap < 0.0 { "below" } else { "above" }
            ));
        }
    }
    let limited: Vec<&str> = rec
        .iter()
        .filter(|r| r.at_limit)
        .map(|r| r.county.as_str())
        .collect();
    if !limited.is_empty() {
        m.push_str(&format!(
            " In county {} the tables differ by more than this program adjusts (t stops at {TILT_LIMIT}), \
             so the population there still differs from B01001. Check the group quarters counts.",
            limited.join(", ")
        ));
    }
    m.push_str(&format!(
        " Each block group's age controls keep its B01001 age shares and add to the people its households \
         hold plus its group quarters residents; {zones_moved_10} of {n_zones} block-group totals moved by \
         more than 10 percent from B01001. Households of 7 or more persons count as {} persons{}.",
        match m7_all {
            Some(_) if m7_by_puma.len() == 1 => format!("{:.2}", m7_by_puma.values().next().unwrap()),
            Some(_) => {
                let lo = m7_by_puma.values().copied().fold(f64::INFINITY, f64::min);
                let hi = m7_by_puma.values().copied().fold(0.0, f64::max);
                format!("{lo:.2} to {hi:.2}")
            }
            None => "7".to_string(),
        },
        match m7_all {
            Some(_) => ", the PUMS mean for their PUMA",
            None => ", because the PUMS records hold no household that large",
        }
    ));
    m.push_str(" The fit report shows the published tables beside the result.");
    // A gap above 1 percent moves the size controls by several percent:
    // the planner should see it.
    let large = rec
        .iter()
        .any(|r| pct(r.size_table_persons, r.population_table_persons).abs() > 1.0);
    if large || !limited.is_empty() {
        warning(m)
    } else {
        info(m)
    }
}

fn fmt_tilt(t: f64) -> String {
    format!("{t:+.4}")
}

/// True when the table has a row at the level for this GEOID.
pub fn has_row(t: &AcsTable, level: AcsLevel, geoid: &str) -> bool {
    let prefix = match level {
        AcsLevel::BlockGroup => "1500000US",
        AcsLevel::Tract => "1400000US",
        _ => return false,
    };
    t.row(&format!("{prefix}{geoid}")).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn income_breaks_snap_to_b19001() {
        // 2024 dollars: CPI 313.689 / 172.2.
        let f = 313.689 / 172.2;
        let b = income_breaks(&[30_000.0, 60_000.0, 100_000.0], f);
        let s: Vec<f64> = b.iter().map(|x| x.snapped_acs).collect();
        assert_eq!(s, [50_000.0, 100_000.0, 200_000.0]);
        assert!((b[0].exact_acs - 54_649.65).abs() < 0.01);
        // Breaks that land on the same boundary merge.
        let b = income_breaks(&[30_000.0, 31_000.0], 1.0);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].snapped_acs, 30_000.0);
    }

    #[test]
    fn age_columns() {
        assert_eq!(b01001_cols(0, 4), ["B01001_003", "B01001_027"]);
        let c = b01001_cols(5, 19);
        assert_eq!(c.len(), 8);
        assert!(c.contains(&"B01001_007".to_string()) && c.contains(&"B01001_031".to_string()));
        assert_eq!(b01001_cols(20, 44).len(), 14);
        assert_eq!(b01001_cols(45, 64).len(), 10);
        assert_eq!(b01001_cols(65, 200).len(), 12);
        // The college ages straddle two groups.
        assert_eq!(b01001_cols(18, 19), ["B01001_007", "B01001_031"]);
        assert_eq!(b01001_cols(20, 24).len(), 6);
        // Every bin is in exactly one group.
        let mut all: Vec<String> = AGE_GROUPS
            .iter()
            .flat_map(|g| b01001_cols(g.2, g.3))
            .collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 46);
    }

    #[test]
    fn size_classes_cover_b11016_once() {
        // Columns 003 to 008 (family) and 010 to 016 (nonfamily), each once.
        let mut c: Vec<u32> = SIZE_CLASSES
            .iter()
            .flat_map(|s| s.4.iter().copied())
            .collect();
        c.sort_unstable();
        assert_eq!(c, [3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15, 16]);
        // Sizes run 1 to 6 and then 7 or more, with no gap.
        for (k, s) in SIZE_CLASSES.iter().enumerate() {
            assert_eq!(s.2 as usize, k + 1);
            assert_eq!(s.3, if k == 6 { u32::MAX } else { k as u32 + 1 });
        }
    }

    fn unit(size: u32, income: f64, workers: u32, at_work: u32) -> SeedUnit {
        SeedUnit {
            serial: "2024HU0000001".into(),
            state: "50".into(),
            puma: "00100".into(),
            kind: UnitKind::Household,
            weight: 10.0,
            size,
            hht: 1,
            tenure: Some(1),
            vehicles: Some(1),
            income_acs: income,
            workers,
            workers_at_work: at_work,
            first_person: 0,
        }
    }

    #[test]
    fn income_group_includes_its_lower_break_only() {
        let g = Incidence::Income {
            lo: 50_000.0,
            hi: 100_000.0,
        };
        assert_eq!(g.value(&unit(2, 49_999.99, 1, 1), &[]), 0);
        assert_eq!(g.value(&unit(2, 50_000.0, 1, 1), &[]), 1);
        assert_eq!(g.value(&unit(2, 99_999.99, 1, 1), &[]), 1);
        assert_eq!(g.value(&unit(2, 100_000.0, 1, 1), &[]), 0);
        // The lowest group takes losses.
        let low = Incidence::Income {
            lo: f64::NEG_INFINITY,
            hi: 50_000.0,
        };
        assert_eq!(low.value(&unit(1, -500.0, 0, 0), &[]), 1);
    }

    #[test]
    fn workers_control_counts_people_at_work_not_all_employed() {
        // Two employed, one of them not at work in the reference week.
        let u = unit(2, 60_000.0, 2, 1);
        let one = Incidence::WorkersAtWork { min: 1, max: 1 };
        let two = Incidence::WorkersAtWork { min: 2, max: 2 };
        assert_eq!(one.value(&u, &[]), 1);
        assert_eq!(two.value(&u, &[]), 0);
        // Size classes: 7 or more is open-ended, 6 is not.
        let seven = Incidence::HouseholdSize {
            min: 7,
            max: u32::MAX,
        };
        let six = Incidence::HouseholdSize { min: 6, max: 6 };
        assert_eq!(seven.value(&unit(11, 0.0, 0, 0), &[]), 1);
        assert_eq!(seven.value(&unit(6, 0.0, 0, 0), &[]), 0);
        assert_eq!(six.value(&unit(6, 0.0, 0, 0), &[]), 1);
        assert_eq!(six.value(&unit(7, 0.0, 0, 0), &[]), 0);
    }

    #[test]
    fn people_come_out_of_the_ages_they_belong_to() {
        // 30 nursing residents from 65 and over.
        let mut a = [10.0, 20.0, 40.0, 30.0, 50.0];
        assert_eq!(
            remove_from_ages(&mut a, 30.0, &[0.0, 0.0, 0.0, 0.0, 1.0]),
            (0.0, 0.0)
        );
        assert_eq!(a, [10.0, 20.0, 40.0, 30.0, 20.0]);
        // 14 adults in proportion to 40 and 30.
        let w = [0.0, 0.0, a[2], a[3], 0.0];
        remove_from_ages(&mut a, 14.0, &w);
        assert!(
            (a[2] - 32.0).abs() < 1e-12 && (a[3] - 24.0).abs() < 1e-12,
            "{a:?}"
        );
        // More nursing residents than seniors: the rest comes from the
        // other ages in proportion, and the count is reported.
        let mut a = [10.0, 20.0, 40.0, 30.0, 5.0];
        let (spill, lost) = remove_from_ages(&mut a, 25.0, &[0.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!((spill, lost), (20.0, 0.0));
        assert_eq!(a[4], 0.0);
        assert!((a.iter().sum::<f64>() - 80.0).abs() < 1e-9);
        assert!(
            (a[0] - 8.0).abs() < 1e-9 && (a[2] - 32.0).abs() < 1e-9,
            "{a:?}"
        );
        // More than the block group holds: what is left over is reported.
        let mut a = [1.0, 0.0, 0.0, 0.0, 2.0];
        let (spill, lost) = remove_from_ages(&mut a, 10.0, &[0.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!((spill, lost), (1.0, 7.0));
        assert!(a.iter().all(|v| v.abs() < 1e-12));
        // Nothing to remove changes nothing.
        let mut a = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(remove_from_ages(&mut a, 0.0, &[1.0; 5]), (0.0, 0.0));
        assert_eq!(a, [1.0, 2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn tilting_keeps_households_and_moves_persons() {
        let n = [30.0, 40.0, 14.0, 10.0, 4.0, 1.0, 1.0];
        let s = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0];
        let (same, p0) = tilted(&n, &s, 0.0);
        assert_eq!(same, n);
        assert!((p0 - 226.0).abs() < 1e-12);
        let (up, p1) = tilted(&n, &s, 0.05);
        assert!((up.iter().sum::<f64>() - 100.0).abs() < 1e-9);
        assert!(p1 > p0);
        // Shares move in order of size: the smallest falls, the largest
        // rises most.
        assert!(up[0] < n[0] && up[6] > n[6]);
        let rel: Vec<f64> = (0..7).map(|k| up[k] / n[k]).collect();
        assert!(rel.windows(2).all(|w| w[1] > w[0]), "{rel:?}");
        // Solving finds the tilt that holds a wanted population.
        let zones = vec![(n, s), ([5.0, 5.0, 0.0, 0.0, 0.0, 0.0, 0.0], s)];
        let base: f64 = zones.iter().map(|(n, s)| tilted(n, s, 0.0).1).sum();
        let (t, limited) = solve_tilt(&zones, base * 1.03);
        assert!(!limited && t > 0.0);
        let got: f64 = zones.iter().map(|(n, s)| tilted(n, s, t).1).sum();
        assert!((got - base * 1.03).abs() < 1e-6, "{got} vs {}", base * 1.03);
        let (t0, _) = solve_tilt(&zones, base);
        assert!(t0.abs() < 1e-9, "{t0}");
        let (down, _) = solve_tilt(&zones, base * 0.98);
        assert!(down < 0.0);
        // A population no table of these households could hold stops at
        // the limit and says so.
        assert_eq!(solve_tilt(&zones, base * 3.0), (TILT_LIMIT, true));
        assert_eq!(solve_tilt(&zones, 1.0), (-TILT_LIMIT, true));
    }
}

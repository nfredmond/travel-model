//! The synthesizer: balance, integerize, and draw households for every zone.
//!
//! The controls arrive already consistent: [`crate::controls`] makes the
//! household size table and the population agree before anything is
//! balanced, so no step below has to trade households of one size for
//! people of another.
//!
//! For each PUMA (the seed geography):
//!
//! 1. **Group.** Seed units with identical incidence on every control are
//!    grouped, and each group carries the sum of its PUMS weights
//!    (PopulationSim's `GROUP_BY_INCIDENCE_SIGNATURE`). Balancing a group
//!    is the same as balancing its members with a common factor.
//! 2. **PUMA balance.** Group weights, scaled so each class (households,
//!    and each group quarters type) starts at its target, are balanced to
//!    the sum of the controls of the PUMA's zones and tracts in the region.
//!    PUMAs that extend past the region are scaled to the region's part.
//! 3. **Tract balance.** When some controls are stated by tract (workers),
//!    each tract starts from the PUMA weights times its share of each class
//!    and is balanced to its tract controls plus the sums of its zones'
//!    controls.
//! 4. **Zone balance.** Each zone starts from its tract's (or PUMA's)
//!    weights times its share and is balanced to its own controls.
//! 5. **Integerize** each zone ([`crate::integerize`]): households and each
//!    group quarters type match their zone totals exactly.
//! 6. **Draw.** A group's count is shared among its member records in
//!    proportion to their PUMS weights, and each record is copied that many
//!    times.
//!
//! Weights are bounded below by zero. Above, a record's weight in an area
//! may not exceed `max_expansion_factor` (30, MTC's Travel Model One
//! setting) times the area's share of the record's starting PUMA weight. The
//! bound is set once, from the PUMA starting weights, and carried down to
//! tracts and zones, so it does not compound from level to level.
//!
//! Each zone draws from its own random stream, seeded from the base seed and
//! the zone's GEOID, so the random draws of one zone do not depend on the
//! zone list. The weights do: every zone starts from its tract's and PUMA's
//! balanced weights, which are fitted to the controls of all the region's
//! zones in that PUMA. Adding or removing a county that shares a PUMA
//! changes the households drawn in the other zones of that PUMA.
//!
//! Person IDs start after the last household ID, so no person ID equals a
//! household ID (see [`SynthPerson::perid`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_core::hash::hash32;
use tm_core::rng::RandomState;
use tm_data::Notice;

use crate::balance::{self, DEFAULT_MAX_ITERATIONS, Problem};
use crate::controls::{Controls, Incidence, Level};
use crate::error::{Result, SynthError, info, warning};
use crate::fit::{BalanceSummary, ControlFit, FitReport};
use crate::integerize::{self, IntProblem};
use crate::recode::GqType;
use crate::seed::{Seed, UnitKind};

/// Settings for a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SynthOptions {
    /// Base random seed.
    pub seed: u32,
    /// Upper bound on a weight as a multiple of its starting weight
    /// (PopulationSim's `max_expansion_factor`; MTC uses 30).
    pub max_expansion_factor: f64,
    /// Pass limit for each balancing run (PopulationSim's default, 10,000).
    pub max_iterations: usize,
    /// Factor that converts ACS dollars to year-2000 dollars
    /// (CPI-U 2000 / CPI-U of the ACS release's last year), for example
    /// 0.549 for 2024 dollars. It has no default: [`synthesize`] refuses to
    /// run without it, because a silent factor of 1 would write ACS dollars
    /// into a column the model reads as year-2000 dollars. [`crate::run`]
    /// fills it in from [`crate::Prepared::income_factor_to_2000`].
    pub income_factor_to_2000: Option<f64>,
}

impl Default for SynthOptions {
    fn default() -> Self {
        Self {
            seed: 0,
            max_expansion_factor: 30.0,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            income_factor_to_2000: None,
        }
    }
}

/// A synthetic household (or one person in noninstitutional group quarters,
/// which the model treats as a one-person household).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SynthHousehold {
    /// The model's `HHID`, from 1.
    pub hhid: u64,
    /// Position of the home zone in the caller's zone list.
    pub zone_index: usize,
    /// Block-group GEOID of the home zone.
    pub zone_geoid: String,
    /// PUMS serial number of the seed record.
    pub serialno: String,
    pub state: String,
    pub puma: String,
    /// MTC `gqtype`: 0 household, 1 college, 2 military, 3 other noninstitutional.
    pub gqtype: u8,
    /// `PERSONS`.
    pub persons: u32,
    /// `HHT` (0 for group quarters).
    pub hht: u8,
    /// `income`: year-2000 dollars, rounded to the dollar.
    pub income_2000: i64,
    /// Income in dollars of the ACS release's last year, rounded.
    pub income_acs: i64,
    /// PUMS `VEH`; `None` for group quarters.
    pub vehicles: Option<u8>,
    /// PUMS `TEN`; `None` for group quarters.
    pub tenure: Option<u8>,
    /// `workers`: employed persons (ESR 1, 2, 4, 5).
    pub workers: u32,
    /// PUMS weight of the seed record.
    pub seed_weight: f64,
    /// This household's persons are `persons[first_person..first_person + persons]`.
    pub first_person: usize,
}

/// A synthetic person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SynthPerson {
    /// The model's `PERID`. Person IDs start one above the last household
    /// ID, so no person ID equals any household ID: with H household rows,
    /// persons are numbered H + 1, H + 2, and so on, in household order.
    /// The borrowed model's stop-frequency preprocessor looks a household
    /// count up by person ID; with overlapping numbers one person's utility
    /// would depend on an unrelated household.
    pub perid: u64,
    pub household_id: u64,
    /// `PNUM`: 1 for the first person (the householder), then in PUMS order.
    pub pnum: u32,
    pub age: u32,
    pub sex: u8,
    pub pemploy: u8,
    pub pstudent: u8,
    pub ptype: u8,
    pub sporder: u32,
    pub esr: Option<u8>,
    pub schg: Option<u8>,
    pub wkhp: Option<u32>,
    pub wkwn: Option<u32>,
}

/// Per-zone totals of the synthetic population, for the land-use table.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ZoneTotals {
    pub zone_index: usize,
    pub geoid: String,
    /// Households, not counting group quarters (MTC land use `TOTHH`).
    pub households: u64,
    /// Persons in households (`HHPOP`).
    pub household_persons: u64,
    /// Persons in noninstitutional group quarters (`GQPOP`).
    pub gq_persons: u64,
    /// Rows in the model's households table: households plus group quarters persons.
    pub model_households: u64,
    /// All persons, households and group quarters (`TOTPOP`).
    pub persons: u64,
    /// `AGE0004`, `AGE0519`, `AGE2044`, `AGE4564`, `AGE65P`.
    pub age_0_4: u64,
    pub age_5_19: u64,
    pub age_20_44: u64,
    pub age_45_64: u64,
    pub age_65_plus: u64,
    /// Employed residents (`EMPRES`; ESR 1, 2, 4, 5).
    pub employed: u64,
    /// Full-time and part-time workers by MTC `pemploy`.
    pub full_time_workers: u64,
    pub part_time_workers: u64,
    /// University students (`ptype` 3).
    pub university_students: u64,
    /// Households by income in year-2000 dollars, in the model's income
    /// segments (`HHINCQ1` to `HHINCQ4`): 30,000 or less; above 30,000 to
    /// 60,000; above 60,000 to 100,000; above 100,000. Each group includes
    /// its upper break, as the model's `income_segment` does
    /// (`annotate_households.csv`: `pd.cut` with bins 30, 60, 100, closed on
    /// the right) and as MTC's controls do (`controls.csv`:
    /// `hh_income_2000 <= 30000`).
    pub income_q1: u64,
    pub income_q2: u64,
    pub income_q3: u64,
    pub income_q4: u64,
}

/// Counts that describe how the seed was used.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunStats {
    pub seed_units: usize,
    pub seed_groups: usize,
    pub seed_units_used: usize,
    /// Most copies of one seed record anywhere in the region.
    pub max_copies_of_one_record: u64,
    pub zones: usize,
    pub zones_with_households: usize,
    /// Among household records whose survey weight entitles them to
    /// [`COPY_RATIO_MIN_SHARE`] or more households, the largest ratio of
    /// copies to that entitlement (the record's PUMS weight times the
    /// PUMA's synthetic households per unit of household weight). 1 means
    /// the record is used exactly as its weight says. 0 when no record
    /// qualifies.
    #[serde(default)]
    pub max_copy_ratio: f64,
    /// Serial number of that record.
    #[serde(default)]
    pub max_copy_ratio_serial: String,
    /// Its copies.
    #[serde(default)]
    pub max_copy_ratio_copies: u64,
    /// Household records (with that entitlement) copied more than three
    /// times their entitlement.
    #[serde(default)]
    pub records_over_three_times_weight: usize,
}

/// A record must be entitled to at least this many households by its survey
/// weight before its copy ratio is reported: below it, whole-number rounding
/// alone moves the ratio (a record entitled to one household that appears
/// in three zones has a ratio of 3).
pub const COPY_RATIO_MIN_SHARE: f64 = 10.0;

/// The synthetic population and its reports.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Synthesis {
    pub households: Vec<SynthHousehold>,
    pub persons: Vec<SynthPerson>,
    pub zone_totals: Vec<ZoneTotals>,
    pub fit: FitReport,
    pub stats: RunStats,
    pub notices: Vec<Notice>,
}

/// The model's income segment (1 to 4) for a household income in year-2000
/// dollars. Each segment includes its upper break: 30,000 is segment 1 and
/// 30,001 is segment 2, as in `annotate_households.csv` (`pd.cut` with bins
/// `[-inf, 30, 60, 100, inf]` on thousands, closed on the right).
pub fn income_group(income_2000: i64) -> u8 {
    match income_2000 {
        i64::MIN..=30_000 => 1,
        30_001..=60_000 => 2,
        60_001..=100_000 => 3,
        _ => 4,
    }
}

/// Class of a seed unit: 0 households, 1 to 3 group quarters by type.
fn class_of(kind: UnitKind) -> u8 {
    match kind {
        UnitKind::Household => 0,
        UnitKind::GroupQuarters(t) => t.code(),
    }
}

const N_CLASSES: usize = 4;

/// Index of the control that sets each class's exact total, if present.
fn class_controls(c: &Controls) -> [Option<usize>; N_CLASSES] {
    let mut out = [None; N_CLASSES];
    out[0] = Some(c.households);
    for (k, s) in c.specs.iter().enumerate() {
        if let Incidence::GroupQuarters(t) = s.incidence {
            out[t.code() as usize] = Some(k);
        }
    }
    out
}

struct Groups {
    /// Member seed-unit indices of each group, in seed order.
    members: Vec<Vec<usize>>,
    class: Vec<u8>,
    /// Full incidence row (every control), sorted by control.
    rows: Vec<Vec<(u32, u16)>>,
    /// Row restricted to block-group controls.
    bg_rows: Vec<Vec<(u32, u16)>>,
    /// Sum of the members' PUMS weights.
    weight: Vec<f64>,
}

fn group_units(seed: &Seed, units: &[usize], controls: &Controls) -> Groups {
    // (class, incidence row) -> member units.
    type Signature = (u8, Vec<(u32, u16)>);
    let mut map: BTreeMap<Signature, Vec<usize>> = BTreeMap::new();
    for &u in units {
        let unit = &seed.units[u];
        let ps = seed.persons_of(unit);
        let row: Vec<(u32, u16)> = controls
            .specs
            .iter()
            .enumerate()
            .filter_map(|(c, s)| {
                let v = s.incidence.value(unit, ps);
                (v > 0).then_some((c as u32, v))
            })
            .collect();
        map.entry((class_of(unit.kind), row)).or_default().push(u);
    }
    let mut g = Groups {
        members: Vec::new(),
        class: Vec::new(),
        rows: Vec::new(),
        bg_rows: Vec::new(),
        weight: Vec::new(),
    };
    for ((class, row), members) in map {
        g.weight
            .push(members.iter().map(|&u| seed.units[u].weight).sum());
        g.bg_rows.push(
            row.iter()
                .copied()
                .filter(|&(c, _)| controls.specs[c as usize].level == Level::BlockGroup)
                .collect(),
        );
        g.class.push(class);
        g.rows.push(row);
        g.members.push(members);
    }
    g
}

/// Per-control incidence columns, optionally keeping only some levels.
fn columns(rows: &[Vec<(u32, u16)>], nc: usize) -> Vec<Vec<(u32, u16)>> {
    let mut cols = vec![Vec::new(); nc];
    for (g, row) in rows.iter().enumerate() {
        for &(c, a) in row {
            cols[c as usize].push((g as u32, a));
        }
    }
    cols
}

/// Class targets from a control vector.
fn class_targets(t: &[f64], cc: &[Option<usize>; N_CLASSES]) -> [f64; N_CLASSES] {
    let mut out = [0.0; N_CLASSES];
    for k in 0..N_CLASSES {
        if let Some(c) = cc[k] {
            out[k] = t[c];
        }
    }
    out
}

/// Starting weights for a child area: the parent's weights times the
/// child's share of each class.
fn child_start(
    parent: &[f64],
    class: &[u8],
    parent_t: &[f64; N_CLASSES],
    child_t: &[f64; N_CLASSES],
) -> Vec<f64> {
    parent
        .iter()
        .zip(class)
        .map(|(&w, &k)| {
            let k = k as usize;
            if parent_t[k] > 0.0 {
                w * child_t[k] / parent_t[k]
            } else {
                0.0
            }
        })
        .collect()
}

#[derive(Default)]
struct Tally {
    runs: usize,
    converged: usize,
    max_iter: usize,
    sum_iter: usize,
}

impl Tally {
    fn add(&mut self, b: &balance::Balanced) {
        self.runs += 1;
        self.converged += usize::from(b.converged);
        self.max_iter = self.max_iter.max(b.iterations);
        self.sum_iter += b.iterations;
    }
    fn summary(&self, level: &str) -> BalanceSummary {
        BalanceSummary {
            level: level.into(),
            runs: self.runs,
            converged: self.converged,
            max_iterations: self.max_iter,
            mean_iterations: if self.runs > 0 {
                self.sum_iter as f64 / self.runs as f64
            } else {
                0.0
            },
        }
    }
}

fn run_balance(
    cols: &[Vec<(u32, u16)>],
    targets: &[f64],
    importance: &[f64],
    master: usize,
    start: &[f64],
    upper: &[f64],
    opts: &SynthOptions,
) -> balance::Balanced {
    let lower = vec![0.0; start.len()];
    balance::balance(&Problem {
        incidence: cols,
        targets,
        importance,
        master: Some(master),
        initial: start,
        lower: &lower,
        upper,
        max_iterations: opts.max_iterations,
    })
}

/// Synthesizes the population for every zone in `controls`.
pub fn synthesize(seed: &Seed, controls: &Controls, opts: &SynthOptions) -> Result<Synthesis> {
    // Every ACS release is later than 2000, so one ACS dollar is worth less
    // than one year-2000 dollar: a factor above 1 is the conversion applied
    // the wrong way round.
    let income_factor = match opts.income_factor_to_2000 {
        Some(f) if f.is_finite() && f > 0.0 && f <= 1.0 => f,
        Some(f) => {
            return Err(SynthError::Invalid(format!(
                "the factor that converts ACS dollars to year-2000 dollars must be above 0 and at most 1 \
                 (CPI-U of 2000 divided by CPI-U of the ACS release's last year); it is {f}"
            )));
        }
        None => {
            return Err(SynthError::Invalid(
                "the factor that converts ACS dollars to year-2000 dollars is not set: call tm_synth::run, or \
                 set SynthOptions::income_factor_to_2000 from Prepared::income_factor_to_2000"
                    .into(),
            ));
        }
    };
    let nc = controls.specs.len();
    let nz = controls.zones.len();
    let cc = class_controls(controls);
    let importance: Vec<f64> = controls.specs.iter().map(|s| s.importance).collect();
    let mut notices: Vec<Notice> = Vec::new();

    // Zones and seed units by PUMA.
    let mut zones_by_puma: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (zi, z) in controls.zones.iter().enumerate() {
        zones_by_puma
            .entry((z.state.clone(), z.puma.clone()))
            .or_default()
            .push(zi);
    }
    let mut units_by_puma: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (u, unit) in seed.units.iter().enumerate() {
        units_by_puma
            .entry((unit.state.clone(), unit.puma.clone()))
            .or_default()
            .push(u);
    }
    let has_tract_controls = controls.specs.iter().any(|s| s.level == Level::Tract);
    let bg_mask: Vec<bool> = controls
        .specs
        .iter()
        .map(|s| s.level == Level::BlockGroup)
        .collect();

    let (mut t_puma, mut t_tract, mut t_zone) =
        (Tally::default(), Tally::default(), Tally::default());
    let (mut err_sel, mut err_fin, mut n_swaps) = (0.0, 0.0, 0usize);
    let mut shortfall = [0u64; N_CLASSES];
    // Per zone: (seed unit, copies), in seed order.
    let mut zone_draws: Vec<Vec<(usize, u32)>> = vec![Vec::new(); nz];
    let mut n_groups = 0;

    for (key, zones) in &zones_by_puma {
        let empty = Vec::new();
        let units = units_by_puma.get(key).unwrap_or(&empty);
        let groups = group_units(seed, units, controls);
        n_groups += groups.members.len();
        let ng = groups.members.len();
        let cols_all = columns(&groups.rows, nc);
        let cols_bg: Vec<Vec<(u32, u16)>> = cols_all
            .iter()
            .enumerate()
            .map(|(c, col)| if bg_mask[c] { col.clone() } else { Vec::new() })
            .collect();

        // PUMA targets: block-group controls summed over zones, tract
        // controls summed over the PUMA's tracts.
        let mut tracts: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for &zi in zones {
            tracts
                .entry(controls.zones[zi].tract.as_str())
                .or_default()
                .push(zi);
        }
        let mut puma_t = vec![0.0; nc];
        for &zi in zones {
            for c in 0..nc {
                if bg_mask[c] {
                    puma_t[c] += controls.zone_targets[zi][c];
                }
            }
        }
        for t in tracts.keys() {
            if let Some(tt) = controls.tract_targets.get(*t) {
                for c in 0..nc {
                    if !bg_mask[c] {
                        puma_t[c] += tt[c];
                    }
                }
            }
        }
        let puma_ct = class_targets(&puma_t, &cc);
        if ng == 0 {
            if puma_ct.iter().any(|&t| t > 0.0) {
                notices.push(warning(format!(
                    "PUMA {}{} has no usable PUMS records, so its {} block groups get no households.",
                    key.0,
                    key.1,
                    zones.len()
                )));
            }
            continue;
        }
        // Start each class at its target.
        let mut class_w = [0.0; N_CLASSES];
        for g in 0..ng {
            class_w[groups.class[g] as usize] += groups.weight[g];
        }
        let start: Vec<f64> = (0..ng)
            .map(|g| {
                let k = groups.class[g] as usize;
                if class_w[k] > 0.0 {
                    groups.weight[g] * puma_ct[k] / class_w[k]
                } else {
                    0.0
                }
            })
            .collect();
        // The most a record may weigh in the PUMA: its starting weight times
        // the expansion factor. Tracts and zones take their share of this
        // same cap, so it does not multiply from level to level.
        let cap: Vec<f64> = start
            .iter()
            .map(|w| w * opts.max_expansion_factor)
            .collect();
        let b = run_balance(
            &cols_all,
            &puma_t,
            &importance,
            controls.households,
            &start,
            &cap,
            opts,
        );
        t_puma.add(&b);
        let puma_w = b.weights;

        for (tract, tzones) in &tracts {
            // Tract weights.
            let (parent_w, parent_ct): (Vec<f64>, [f64; N_CLASSES]) = if has_tract_controls {
                let mut tt = vec![0.0; nc];
                for &zi in tzones {
                    for c in 0..nc {
                        if bg_mask[c] {
                            tt[c] += controls.zone_targets[zi][c];
                        }
                    }
                }
                if let Some(tr) = controls.tract_targets.get(*tract) {
                    for c in 0..nc {
                        if !bg_mask[c] {
                            tt[c] = tr[c];
                        }
                    }
                }
                let tct = class_targets(&tt, &cc);
                if tct.iter().all(|&t| t <= 0.0) {
                    continue;
                }
                let s = child_start(&puma_w, &groups.class, &puma_ct, &tct);
                let cap_t = child_start(&cap, &groups.class, &puma_ct, &tct);
                let b = run_balance(
                    &cols_all,
                    &tt,
                    &importance,
                    controls.households,
                    &s,
                    &cap_t,
                    opts,
                );
                t_tract.add(&b);
                (b.weights, tct)
            } else {
                (puma_w.clone(), puma_ct)
            };
            for &zi in tzones {
                let zt = &controls.zone_targets[zi];
                let zct = class_targets(zt, &cc);
                if zct.iter().all(|&t| t <= 0.0) {
                    continue;
                }
                let s = child_start(&parent_w, &groups.class, &parent_ct, &zct);
                let cap_z = child_start(&cap, &groups.class, &puma_ct, &zct);
                let b = run_balance(
                    &cols_bg,
                    zt,
                    &importance,
                    controls.households,
                    &s,
                    &cap_z,
                    opts,
                );
                t_zone.add(&b);
                let zone = &controls.zones[zi];
                let mut rng = RandomState::from_array(&[opts.seed, hash32(&zone.geoid)]);
                let totals: Vec<u64> = zct.iter().map(|&t| t.round().max(0.0) as u64).collect();
                let bg_targets: Vec<f64> = (0..nc)
                    .map(|c| if bg_mask[c] { zt[c] } else { 0.0 })
                    .collect();
                let r = integerize::integerize(
                    &IntProblem {
                        weights: &b.weights,
                        class: &groups.class,
                        totals: &totals,
                        rows: &groups.bg_rows,
                        targets: &bg_targets,
                    },
                    &mut rng,
                );
                err_sel += r.error_selected;
                err_fin += r.error_final;
                n_swaps += r.swaps;
                for k in 0..N_CLASSES {
                    shortfall[k] += r.shortfall[k];
                }
                let mut draws: Vec<(usize, u32)> = Vec::new();
                for g in 0..ng {
                    if r.counts[g] == 0 {
                        continue;
                    }
                    let m = &groups.members[g];
                    let w: Vec<f64> = m.iter().map(|&u| seed.units[u].weight).collect();
                    let split = integerize::apportion(r.counts[g], &w, &mut rng);
                    for (&u, &k) in m.iter().zip(&split) {
                        if k > 0 {
                            draws.push((u, k));
                        }
                    }
                }
                draws.sort_unstable();
                zone_draws[zi] = draws;
            }
        }
    }

    // Build the tables in zone order.
    // Person IDs start after the last household ID, so no person ID equals
    // a household ID.
    let household_rows: u64 = zone_draws
        .iter()
        .flat_map(|d| d.iter().map(|&(_, k)| k as u64))
        .sum();
    let mut households = Vec::new();
    let mut persons = Vec::new();
    let mut copies = vec![0u64; seed.units.len()];
    for (zi, draws) in zone_draws.iter().enumerate() {
        let z = &controls.zones[zi];
        for &(u, k) in draws {
            let unit = &seed.units[u];
            copies[u] += k as u64;
            for _ in 0..k {
                let hhid = households.len() as u64 + 1;
                let first_person = persons.len();
                for (j, p) in seed.persons_of(unit).iter().enumerate() {
                    persons.push(SynthPerson {
                        perid: household_rows + persons.len() as u64 + 1,
                        household_id: hhid,
                        pnum: j as u32 + 1,
                        age: p.age,
                        sex: p.sex,
                        pemploy: p.pemploy,
                        pstudent: p.pstudent,
                        ptype: p.ptype,
                        sporder: p.sporder,
                        esr: p.esr,
                        schg: p.schg,
                        wkhp: p.wkhp,
                        wkwn: p.wkwn,
                    });
                }
                households.push(SynthHousehold {
                    hhid,
                    zone_index: z.index,
                    zone_geoid: z.geoid.clone(),
                    serialno: unit.serial.clone(),
                    state: unit.state.clone(),
                    puma: unit.puma.clone(),
                    gqtype: unit.kind.gqtype(),
                    persons: unit.size,
                    hht: unit.hht,
                    income_2000: (unit.income_acs * income_factor).round() as i64,
                    income_acs: unit.income_acs.round() as i64,
                    vehicles: unit.vehicles,
                    tenure: unit.tenure,
                    workers: unit.workers,
                    seed_weight: unit.weight,
                    first_person,
                });
            }
        }
    }

    // Results by zone for every control, then the fit report.
    let mut results = vec![vec![0.0; nc]; nz];
    for (zi, draws) in zone_draws.iter().enumerate() {
        for &(u, k) in draws {
            let unit = &seed.units[u];
            let ps = seed.persons_of(unit);
            for (c, s) in controls.specs.iter().enumerate() {
                let v = s.incidence.value(unit, ps);
                if v > 0 {
                    results[zi][c] += k as f64 * v as f64;
                }
            }
        }
    }
    let mut fits = Vec::new();
    for (c, s) in controls.specs.iter().enumerate() {
        match s.level {
            Level::BlockGroup => {
                let areas: Vec<&str> = controls.zones.iter().map(|z| z.geoid.as_str()).collect();
                let t: Vec<f64> = controls.zone_targets.iter().map(|r| r[c]).collect();
                let r: Vec<f64> = results.iter().map(|r| r[c]).collect();
                fits.push(ControlFit::compute(
                    &s.name,
                    &s.label,
                    s.level.label(),
                    &s.source,
                    &areas,
                    &t,
                    &r,
                ));
            }
            Level::Tract => {
                let mut by_tract: BTreeMap<&str, f64> = BTreeMap::new();
                for (zi, z) in controls.zones.iter().enumerate() {
                    *by_tract.entry(z.tract.as_str()).or_default() += results[zi][c];
                }
                let areas: Vec<&str> = by_tract.keys().copied().collect();
                let t: Vec<f64> = areas
                    .iter()
                    .map(|a| controls.tract_targets.get(*a).map_or(0.0, |v| v[c]))
                    .collect();
                let r: Vec<f64> = by_tract.values().copied().collect();
                fits.push(ControlFit::compute(
                    &s.name,
                    &s.label,
                    s.level.label(),
                    &s.source,
                    &areas,
                    &t,
                    &r,
                ));
            }
        }
    }
    // Persons of all ages: the sum of the age controls.
    let age_specs: Vec<usize> = (0..nc)
        .filter(|&c| matches!(controls.specs[c].incidence, Incidence::PersonsAge { .. }))
        .collect();
    if !age_specs.is_empty() {
        let areas: Vec<&str> = controls.zones.iter().map(|z| z.geoid.as_str()).collect();
        let t: Vec<f64> = controls
            .zone_targets
            .iter()
            .map(|r| age_specs.iter().map(|&c| r[c]).sum())
            .collect();
        let r: Vec<f64> = results
            .iter()
            .map(|r| age_specs.iter().map(|&c| r[c]).sum())
            .collect();
        fits.push(ControlFit::compute(
            "persons_total",
            "Persons of all ages (sum of the age controls; not a control itself)",
            "block group",
            &controls.specs[age_specs[0]].source,
            &areas,
            &t,
            &r,
        ));
    }

    // Published totals that are not controls, beside the result.
    for r in &controls.references {
        if r.zone_values.len() != nz {
            continue;
        }
        let areas: Vec<&str> = controls.zones.iter().map(|z| z.geoid.as_str()).collect();
        let mut got = vec![0.0; nz];
        for (zi, draws) in zone_draws.iter().enumerate() {
            for &(u, k) in draws {
                let unit = &seed.units[u];
                let v = r.incidence.value(unit, seed.persons_of(unit));
                got[zi] += k as f64 * v as f64;
            }
        }
        fits.push(ControlFit::compute(
            &r.name,
            &r.label,
            "block group",
            &r.source,
            &areas,
            &r.zone_values,
            &got,
        ));
    }

    // Zone totals.
    let mut zone_totals: Vec<ZoneTotals> = controls
        .zones
        .iter()
        .map(|z| ZoneTotals {
            zone_index: z.index,
            geoid: z.geoid.clone(),
            ..Default::default()
        })
        .collect();
    for h in &households {
        let t = &mut zone_totals[h.zone_index];
        t.model_households += 1;
        if h.gqtype == 0 {
            t.households += 1;
            t.household_persons += h.persons as u64;
            match income_group(h.income_2000) {
                1 => t.income_q1 += 1,
                2 => t.income_q2 += 1,
                3 => t.income_q3 += 1,
                _ => t.income_q4 += 1,
            }
        } else {
            t.gq_persons += h.persons as u64;
        }
        for p in &persons[h.first_person..h.first_person + h.persons as usize] {
            t.persons += 1;
            match p.age {
                0..=4 => t.age_0_4 += 1,
                5..=19 => t.age_5_19 += 1,
                20..=44 => t.age_20_44 += 1,
                45..=64 => t.age_45_64 += 1,
                _ => t.age_65_plus += 1,
            }
            t.employed += u64::from(crate::recode::employed(p.esr));
            t.full_time_workers += u64::from(p.pemploy == 1);
            t.part_time_workers += u64::from(p.pemploy == 2);
            t.university_students += u64::from(p.ptype == 3);
        }
    }

    for (k, &s) in shortfall.iter().enumerate() {
        if s > 0 {
            let what = match k {
                0 => "households".to_string(),
                _ => format!(
                    "residents of {}",
                    [
                        GqType::College,
                        GqType::Military,
                        GqType::OtherNoninstitutional
                    ][k - 1]
                        .label()
                ),
            };
            notices.push(warning(format!(
                "{s} {what} could not be placed: their PUMAs have no PUMS records of that kind."
            )));
        }
    }
    let used = copies.iter().filter(|&&c| c > 0).count();
    let max_copies = copies.iter().copied().max().unwrap_or(0);
    // Use of each household record against its survey weight, PUMA by PUMA.
    let mut puma_use: BTreeMap<(&str, &str), (f64, u64)> = BTreeMap::new();
    for (u, unit) in seed.units.iter().enumerate() {
        if unit.kind == UnitKind::Household {
            let e = puma_use
                .entry((unit.state.as_str(), unit.puma.as_str()))
                .or_default();
            e.0 += unit.weight;
            e.1 += copies[u];
        }
    }
    let (mut worst_ratio, mut worst_unit, mut over_three) = (0.0f64, None, 0usize);
    for (u, unit) in seed.units.iter().enumerate() {
        if unit.kind != UnitKind::Household {
            continue;
        }
        let (w, n) = puma_use[&(unit.state.as_str(), unit.puma.as_str())];
        if w <= 0.0 || n == 0 {
            continue;
        }
        let share = unit.weight * n as f64 / w;
        if share < COPY_RATIO_MIN_SHARE {
            continue;
        }
        let ratio = copies[u] as f64 / share;
        if ratio > 3.0 {
            over_three += 1;
        }
        if ratio > worst_ratio {
            worst_ratio = ratio;
            worst_unit = Some(u);
        }
    }
    let mut seed_use = format!(
        "Seed use: {used} of {} PUMS records appear in the synthetic population; the most-copied record \
         appears {max_copies} times.",
        seed.units.len()
    );
    if let Some(u) = worst_unit {
        let unit = &seed.units[u];
        seed_use.push_str(&format!(
            " Against survey weight, the household record used most beyond its share is {} ({} persons, \
             PUMS weight {:.0}): {} copies, {:.1} times its share. Records used more than 3 times their share: {} \
             (among records whose weight entitles them to {:.0} or more households).",
            unit.serial,
            unit.size,
            unit.weight,
            copies[u],
            worst_ratio,
            over_three,
            COPY_RATIO_MIN_SHARE
        ));
    }
    seed_use.push_str(&format!(
        " No record may weigh more than {} times its share of its PUMA's households (MTC's setting).",
        opts.max_expansion_factor
    ));
    notices.push(info(seed_use));
    let mut balancing = vec![t_puma.summary("PUMA")];
    if has_tract_controls {
        balancing.push(t_tract.summary("tract"));
    }
    balancing.push(t_zone.summary("block group"));
    let not_converged: usize = balancing.iter().map(|b| b.runs - b.converged).sum();
    if not_converged > 0 {
        notices.push(warning(format!(
            "{not_converged} balancing runs stopped at the pass limit ({}) before converging; the fit report \
             shows the result.",
            opts.max_iterations
        )));
    }
    let zones_with = zone_draws.iter().filter(|d| !d.is_empty()).count();
    Ok(Synthesis {
        households,
        persons,
        zone_totals,
        fit: FitReport {
            controls: fits,
            balancing,
            integerization_error_selected: err_sel,
            integerization_error_final: err_fin,
            integerization_swaps: n_swaps,
        },
        stats: RunStats {
            seed_units: seed.units.len(),
            seed_groups: n_groups,
            seed_units_used: used,
            max_copies_of_one_record: max_copies,
            zones: nz,
            zones_with_households: zones_with,
            max_copy_ratio: worst_ratio,
            max_copy_ratio_serial: worst_unit
                .map(|u| seed.units[u].serial.clone())
                .unwrap_or_default(),
            max_copy_ratio_copies: worst_unit.map_or(0, |u| copies[u]),
            records_over_three_times_weight: over_three,
        },
        notices,
    })
}

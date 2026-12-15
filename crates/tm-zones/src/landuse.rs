//! The land-use table in the Travel Model One (MTC) layout that
//! `packs/mtc-tm1/configs/settings.yaml` reads as `land_use.csv`.
//!
//! How the model uses each column (from `packs/mtc-tm1/configs/`), which
//! sets how much care each gets:
//!
//! - `TOTHH`, `TOTEMP`, `RESACRE`, `CIACRE`: `annotate_landuse.csv` builds
//!   household and employment density per developed acre and a density index
//!   from them. The index enters auto ownership (`auto_ownership.csv`) and
//!   tour and trip mode choice. `RESACRE + CIACRE` must be above zero in
//!   every zone, or the index is not a number.
//! - `TOTPOP`, `TOTEMP`, `TOTACRE`: the mode choice preprocessors build a
//!   density per square mile from them; `TOTACRE` must be above zero.
//! - `TOTEMP`, `RETEMPN`: accessibility (`accessibility.csv`).
//! - `TOTHH`, the six employment columns, `AGE0519`, `HSENROLL`, `COLLFTE`,
//!   `COLLPTE`: destination size terms (`destination_choice_size_terms.csv`).
//! - `area_type`: CBD, urban, and suburban dummies in scheduling, stop
//!   frequency, at-work subtours, trip destination, and mode choice,
//!   through `cbd_threshold` (2), `urban_threshold` (4), and
//!   `rural_threshold` (6) in `settings.yaml`.
//! - `PRKCST`, `OPRKCST`, `TERMINAL`, `TOPOLOGY`: mode choice.
//! - `COUNTY` (renamed `county_id`): equality tests against Bay Area county
//!   codes 1 to 9 in `auto_ownership.csv` and `free_parking.csv`.
//! - `DISTRICT`, `SD`: kept by `settings.yaml` but used by no expression.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::acs::{AcsData, AcsLevel, AcsValue};
use tm_data::provenance::Severity;
use tm_data::region::LonLat;

use crate::error::{Error, Result};
use crate::geom::M2_PER_ACRE;
use crate::notice::{NoticeKind, ZoneNotice, push_notice};
use crate::sectors::{MTC_SECTORS, SECTOR_SOURCE};
use crate::zones::{JobsByBlock, ZoneSystem};

/// Columns in the order of the example `land_use.csv`, limited to the ones
/// `settings.yaml` keeps.
pub const LAND_USE_COLUMNS: [&str; 25] = [
    "TAZ",
    "DISTRICT",
    "SD",
    "COUNTY",
    "TOTHH",
    "TOTPOP",
    "TOTACRE",
    "RESACRE",
    "CIACRE",
    "TOTEMP",
    "AGE0519",
    "RETEMPN",
    "FPSEMPN",
    "HEREMPN",
    "OTHEMPN",
    "AGREMPN",
    "MWTEMPN",
    "PRKCST",
    "OPRKCST",
    "area_type",
    "HSENROLL",
    "COLLFTE",
    "COLLPTE",
    "TOPOLOGY",
    "TERMINAL",
];

/// Source for the area type definition.
pub const AREA_TYPE_SOURCE: &str = "MTC, Master Network Lookup Tables, \"Area Type (AT)\": density = (total population + \
     2.5 x total employment) / (developed residential acres + developed commercial acres); >300 regional core (0), \
     100-300 CBD (1), 55-100 urban business (2), 30-55 urban (3), 6-30 suburban (4), <6 rural (5) \
     (github.com/BayAreaMetro/modeling-website/wiki/MasterNetworkLookupTables, read 2026-11-15); the same density in \
     travel-model-one MtcProcessAbagData.java lines 166-171; lower bounds inclusive as in travel-model-two \
     model-files/scripts/preprocess/codeLinkAreaType.py lines 85-96 (github.com/BayAreaMetro/travel-model-two, branch \
     TM2.1, read 2026-11-15; the script is not on the master branch, and it divides by total acres within half a \
     mile, so it is cited for the bounds only)";

/// MTC's full zone table, used to check the formulas and for the figures
/// quoted in notices.
pub const MTC_FULL_TABLE_SOURCE: &str = "MTC Travel Model One zone data for 1,454 zones as distributed with ActivitySim: \
     mtc_data_full/land_use.csv (github.com/ActivitySim/activitysim_resources, read 2026-11-15)";

/// The largest terminal time MTC's table gives a zone with paid parking,
/// rounded up (5.89564 minutes, zone 1). Zones above it are counted in a
/// notice.
pub const MTC_HIGHEST_PRICED_TERMINAL: f64 = 5.9;

/// Source for the terminal time formula.
pub const TERMINAL_SOURCE: &str = "MTC travel-model-one, MtcProcessAbagData.java lines 71-73 and 166-203 and \
     utilities/taz-data-builder/buildTazdata.py lines 27-82 (commit 69217ac, read 2026-11-15): terminal time = \
     0.01 x [89.74158 + 1.71712 x area-type density x (1 - P) + 66.57370 x ln(TOTEMP / CIACRE + 1) x P], P = 1 when \
     PRKCST > 0; reproduces all 25 TERMINAL values in ActivitySim's prototype_mtc land_use.csv within 4.1e-6 minutes \
     (all 25 have paid parking) and all 1,454 in MTC's full table, 1,369 of them with no parking cost, within 1e-5";

/// MTC area type codes.
pub const AREA_TYPE_NAMES: [&str; 6] = [
    "regional core",
    "central business district",
    "urban business",
    "urban",
    "suburban",
    "rural",
];

/// Persons, households, and persons aged 5 to 19 for one zone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopulationTotals {
    pub households: i64,
    pub persons: i64,
    pub persons_5_19: i64,
}

/// A school with grades 9 to 12 enrollment, or a college, as a point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnrollmentPoint {
    /// Source identifier (NCES school ID, PSS PPIN, IPEDS UNITID).
    pub id: String,
    pub name: String,
    pub location: LonLat,
    /// Five-digit county GEOID from the source.
    pub county_geoid: String,
    /// High schools: grades 9 to 12. Colleges: full-time students.
    pub enrollment: f64,
    /// Colleges: part-time students. High schools: 0.
    pub part_time: f64,
}

/// What the land-use table is built from. Every input but the zones is optional;
/// a missing input leaves its columns at zero with a notice.
#[derive(Clone, Copy, Debug, Default)]
pub struct LandUseInputs<'a> {
    /// ACS block-group tables B11001 (households) and B01001 (sex by age).
    pub acs: Option<&'a AcsData>,
    /// Per-zone totals from the synthetic population. When given they win
    /// for `TOTHH`, `TOTPOP`, and `AGE0519`, so the table agrees with the
    /// population the model runs. A zone missing from the map gets zeros.
    pub population: Option<&'a BTreeMap<u32, PopulationTotals>>,
    /// LODES jobs by block.
    pub jobs: Option<&'a JobsByBlock>,
    /// Public and private schools with grades 9 to 12 enrollment.
    pub high_schools: Option<&'a [EnrollmentPoint]>,
    /// Colleges with full-time and part-time enrollment.
    pub colleges: Option<&'a [EnrollmentPoint]>,
    /// Citations for the school and college data, shown in notices.
    pub school_sources: &'a [String],
}

/// One row of the land-use table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(non_snake_case)]
pub struct LandUseRow {
    pub TAZ: u32,
    pub DISTRICT: u32,
    pub SD: u32,
    pub COUNTY: u32,
    pub TOTHH: i64,
    pub TOTPOP: i64,
    pub TOTACRE: f64,
    pub RESACRE: f64,
    pub CIACRE: f64,
    pub TOTEMP: i64,
    pub AGE0519: i64,
    pub RETEMPN: i64,
    pub FPSEMPN: i64,
    pub HEREMPN: i64,
    pub OTHEMPN: i64,
    pub AGREMPN: i64,
    pub MWTEMPN: i64,
    pub PRKCST: f64,
    pub OPRKCST: f64,
    pub area_type: u8,
    pub HSENROLL: f64,
    pub COLLFTE: f64,
    pub COLLPTE: f64,
    pub TOPOLOGY: u8,
    pub TERMINAL: f64,
    /// Not written to `land_use.csv`: the area-type density
    /// (TOTPOP + 2.5 x TOTEMP) / (RESACRE + CIACRE).
    pub area_type_density: f64,
}

/// The land-use table with its notices.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LandUseTable {
    pub rows: Vec<LandUseRow>,
    pub notices: Vec<ZoneNotice>,
    /// Zone GEOIDs, in row order, for joining.
    pub geoids: Vec<String>,
}

impl LandUseTable {
    pub fn total(&self, f: impl Fn(&LandUseRow) -> f64) -> f64 {
        self.rows.iter().map(f).sum()
    }

    /// Zones by area type code 0 to 5.
    pub fn area_type_counts(&self) -> [usize; 6] {
        let mut c = [0; 6];
        for r in &self.rows {
            c[r.area_type as usize] += 1;
        }
        c
    }
}

/// MTC area type from the area-type density (lower bounds inclusive).
pub fn area_type(density: f64) -> u8 {
    if density < 6.0 {
        5
    } else if density < 30.0 {
        4
    } else if density < 55.0 {
        3
    } else if density < 100.0 {
        2
    } else if density < 300.0 {
        1
    } else {
        0
    }
}

/// MTC terminal time in minutes. Each density is zero when its denominator is.
pub fn terminal_time(area_type_density: f64, totemp: f64, ciacre: f64, prkcst: f64) -> f64 {
    let p = if prkcst > 0.0 { 1.0 } else { 0.0 };
    let emp_density = if ciacre > 0.0 { totemp / ciacre } else { 0.0 };
    0.01 * (89.741_58
        + 1.717_12 * area_type_density * (1.0 - p)
        + 66.573_70 * tm_core::math::ln(emp_density + 1.0) * p)
}

/// Residential and commercial-industrial acres of one zone from its 2020
/// blocks: a block's whole land area counts as developed when it has
/// residents, housing units, or jobs, split between the two uses by its
/// residents and jobs. Blocks with none of the three count as undeveloped.
///
/// The residential weight is the block's 2020 residents, so a block where
/// people live in group quarters (a dormitory, barracks, or prison has
/// residents and no housing units) is developed land. A block with homes and
/// no residents (vacant or seasonal homes) counts one per housing unit. One
/// resident weighs the same as one job: in MTC's own table a job takes 0.69
/// times the land of a resident (11.9 residents per residential acre, 17.2
/// jobs per commercial-industrial acre) and 0.25 times the land of a
/// household ([`MTC_FULL_TABLE_SOURCE`]), so residents are the closer match.
/// The split matters only to terminal time in zones with a parking cost;
/// every density uses the sum.
pub fn developed_acres(zone: &crate::zones::Zone) -> (f64, f64) {
    let (mut res, mut ci) = (0.0, 0.0);
    for b in &zone.blocks {
        let h = if b.population > 0 {
            b.population as f64
        } else {
            b.housing_units.max(0) as f64
        };
        let j = b.jobs.max(0) as f64;
        if b.land_area_m2 <= 0 || h + j <= 0.0 {
            continue;
        }
        let acres = b.land_area_m2 as f64 / M2_PER_ACRE;
        res += acres * h / (h + j);
        ci += acres * j / (h + j);
    }
    (res, ci)
}

fn round_to(x: f64, places: i32) -> f64 {
    let k = 10f64.powi(places);
    (x * k).round() / k
}

/// ACS block-group values: households, persons, persons 5 to 19.
fn acs_totals(acs: &AcsData) -> Result<BTreeMap<String, PopulationTotals>> {
    let hh = acs
        .table("B11001")
        .ok_or_else(|| Error::new("the ACS data lack table B11001 (households)"))?;
    let age = acs
        .table("B01001")
        .ok_or_else(|| Error::new("the ACS data lack table B01001 (sex by age)"))?;
    let col = |t: &tm_data::acs::AcsTable, id: &str| -> Result<usize> {
        t.column(id)
            .ok_or_else(|| Error::new(format!("ACS table {} has no column {id}", t.table_id)))
    };
    let hh_c = col(hh, "B11001_001")?;
    let pop_c = col(age, "B01001_001")?;
    // Male 5-9, 10-14, 15-17, 18-19 and female 5-9, 10-14, 15-17, 18-19.
    let kid_ids = [
        "B01001_004",
        "B01001_005",
        "B01001_006",
        "B01001_007",
        "B01001_028",
        "B01001_029",
        "B01001_030",
        "B01001_031",
    ];
    let kid_c: Vec<usize> = kid_ids
        .iter()
        .map(|id| col(age, id))
        .collect::<Result<_>>()?;
    let int = |v: &AcsValue, what: &str, g: &str| -> Result<i64> {
        v.as_int().ok_or_else(|| {
            Error::new(format!(
                "ACS {what} for block group {g} is not a count: {v:?}"
            ))
        })
    };
    let mut out: BTreeMap<String, PopulationTotals> = BTreeMap::new();
    for r in hh.rows_at(AcsLevel::BlockGroup) {
        out.entry(r.geoid().to_string()).or_default().households =
            int(&r.estimates[hh_c], "households", r.geoid())?;
    }
    for r in age.rows_at(AcsLevel::BlockGroup) {
        let e = out.entry(r.geoid().to_string()).or_default();
        e.persons = int(&r.estimates[pop_c], "population", r.geoid())?;
        let mut k = 0;
        for &c in &kid_c {
            k += int(&r.estimates[c], "persons 5 to 19", r.geoid())?;
        }
        e.persons_5_19 = k;
    }
    Ok(out)
}

/// Assigns enrollment points to zones: the zone that contains the point, or,
/// for a point in a region county that falls in no zone (on water or a
/// boundary), the zone with the nearest centroid. Points in other counties are
/// left out. Returns per-zone (full-time or grade 9-12, part-time) sums and
/// counts (placed in a zone, moved to the nearest zone, outside the region).
fn assign_points(
    zs: &ZoneSystem,
    points: &[EnrollmentPoint],
) -> (BTreeMap<u32, (f64, f64)>, usize, usize, usize) {
    let counties: std::collections::BTreeSet<&str> =
        zs.zones.iter().map(|z| z.county_geoid()).collect();
    let mut sums: BTreeMap<u32, (f64, f64)> = BTreeMap::new();
    let (mut inside, mut nearest, mut outside) = (0, 0, 0);
    // Sorted by ID so sums are added in a fixed order.
    let mut order: Vec<&EnrollmentPoint> = points.iter().collect();
    order.sort_by(|a, b| a.id.cmp(&b.id));
    for p in order {
        let z = match zs.locate(p.location) {
            Some(z) => {
                inside += 1;
                Some(z)
            }
            None if counties.contains(p.county_geoid.as_str()) => {
                nearest += 1;
                zs.nearest_zone(p.location)
            }
            None => {
                outside += 1;
                None
            }
        };
        if let Some(z) = z {
            let e = sums.entry(z).or_default();
            e.0 += p.enrollment;
            e.1 += p.part_time;
        }
    }
    (sums, inside, nearest, outside)
}

/// Builds the land-use table.
pub fn build_land_use(zs: &ZoneSystem, inputs: &LandUseInputs) -> Result<LandUseTable> {
    let mut notices: Vec<ZoneNotice> = Vec::new();
    let n = zs.zones.len();

    // Households, persons, persons 5 to 19.
    let mut pop: Vec<PopulationTotals> = vec![PopulationTotals::default(); n];
    if let Some(synth) = inputs.population {
        for (&zid, t) in synth {
            if zid == 0 || zid as usize > n {
                return Err(Error::new(format!(
                    "the synthetic population names zone {zid}, but zones run 1 to {n}"
                )));
            }
            pop[zid as usize - 1] = *t;
        }
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-population-source",
                NoticeKind::Decision,
                Severity::Info,
                "TOTHH, TOTPOP, and AGE0519 are the synthetic population's own totals by zone, so the table agrees \
                 with the households the model simulates.",
            )
            .columns(&["TOTHH", "TOTPOP", "AGE0519"]),
        );
    } else if let Some(acs) = inputs.acs {
        let by_bg = acs_totals(acs)?;
        let mut missing = Vec::new();
        for (i, z) in zs.zones.iter().enumerate() {
            match by_bg.get(&z.geoid) {
                Some(t) => pop[i] = *t,
                None => missing.push(z.geoid.clone()),
            }
        }
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-population-source",
                NoticeKind::Decision,
                Severity::Info,
                format!(
                    "TOTHH is ACS households (B11001_001), TOTPOP is ACS total population including group quarters \
                     (B01001_001), and AGE0519 is the sum of the eight B01001 cells for ages 5 to 19, by block group \
                     from the {} ACS 5-year estimates. These are estimates with margins of error; replace them with the \
                     synthetic population's totals once it is built.",
                    acs.vintage.describe()
                ),
            )
            .columns(&["TOTHH", "TOTPOP", "AGE0519"])
            .source(format!("U.S. Census Bureau, American Community Survey 5-year estimates, {}, tables B11001 and B01001", acs.vintage.describe())),
        );
        if !missing.is_empty() {
            push_notice(
                &mut notices,
                ZoneNotice::new(
                    "landuse-acs-missing",
                    NoticeKind::DataGap,
                    Severity::Warning,
                    format!(
                        "{} zones have no ACS block-group row ({}), so their households and population are zero. \
                         The block-group boundaries ({}) and the ACS geography may come from different years.",
                        missing.len(),
                        missing.join(", "),
                        zs.boundary_year
                    ),
                )
                .columns(&["TOTHH", "TOTPOP", "AGE0519"]),
            );
        }
    } else {
        return Err(Error::new(
            "the land-use table needs ACS tables or synthetic population totals",
        ));
    }

    // Jobs by zone and MTC sector.
    let mut emp: Vec<[i64; 6]> = vec![[0; 6]; n];
    let mut totemp: Vec<i64> = vec![0; n];
    if let Some(j) = inputs.jobs {
        let c000 = j
            .column("C000")
            .ok_or_else(|| Error::new("the LODES table has no C000 column"))?;
        let sector_cols: Vec<Vec<usize>> = MTC_SECTORS
            .iter()
            .map(|s| {
                s.lodes
                    .iter()
                    .map(|c| {
                        j.column(c)
                            .ok_or_else(|| Error::new(format!("the LODES table has no {c} column")))
                    })
                    .collect::<Result<Vec<usize>>>()
            })
            .collect::<Result<_>>()?;
        let mut outside = 0i64;
        for (block, v) in &j.blocks {
            let Some(z) = zs.zone_of_block(block) else {
                if zs.zones.iter().any(|z| block.starts_with(z.county_geoid())) {
                    outside += v[c000];
                }
                continue;
            };
            let i = z as usize - 1;
            totemp[i] += v[c000];
            for (k, cols) in sector_cols.iter().enumerate() {
                emp[i][k] += cols.iter().map(|&c| v[c]).sum::<i64>();
            }
        }
        if outside > 0 {
            return Err(Error::new(format!(
                "{outside} LODES jobs in the region's counties could not be placed in a zone"
            )));
        }
        for i in 0..n {
            let s: i64 = emp[i].iter().sum();
            if s != totemp[i] {
                return Err(Error::new(format!(
                    "zone {}: the six sectors sum to {s} jobs but LODES C000 is {}",
                    i + 1,
                    totemp[i]
                )));
            }
        }
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-employment-source",
                NoticeKind::Estimate,
                Severity::Info,
                format!(
                    "Jobs are LODES workplace area characteristics, all jobs (JT00), by 2020 block ({}). LODES counts \
                     jobs, not workers: a person with two jobs counts twice. Every job located in the region is counted, \
                     whoever holds it: the table is not scaled down to the jobs held by people who live in the region, \
                     as MTC's script does for the Bay Area. The run scales destination size terms to the workers it \
                     places. Sectors follow MTC's crosswalk: {}.",
                    j.years.join(", "),
                    MTC_SECTORS
                        .iter()
                        .map(|s| format!("{} = {}", s.column, s.lodes.join("+")))
                        .collect::<Vec<_>>()
                        .join("; ")
                ),
            )
            .columns(&["TOTEMP", "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN"])
            .source(SECTOR_SOURCE),
        );
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-employment-gaps",
                NoticeKind::DataGap,
                Severity::Warning,
                "LODES covers jobs in state unemployment insurance records plus federal civilian jobs from the Office \
                 of Personnel Management. It leaves out the self-employed, the military, informally employed people, \
                 and several federal agencies including the U.S. Postal Service, so TOTEMP runs below a full job count. \
                 MTC adds self-employment and Postal Service estimates to its Bay Area data; this table does not.",
            )
            .columns(&["TOTEMP", "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN"])
            .source("U.S. Census Bureau, \"Federal Employment in LODES/OnTheMap\" (OTM20230315)")
            .source("U.S. Census Bureau, LODES Technical Documentation 8.5, rev. 20261019"),
        );
    } else {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-employment-missing",
                NoticeKind::DataGap,
                Severity::Warning,
                "No LODES data were supplied, so every employment column is zero.",
            )
            .columns(&[
                "TOTEMP", "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN",
            ]),
        );
    }

    // Schools and colleges.
    let mut hs = vec![0.0; n];
    let mut coll = vec![(0.0, 0.0); n];
    match inputs.high_schools {
        Some(points) => {
            let (sums, inside, nearest, outside) = assign_points(zs, points);
            for (z, (e, _)) in sums {
                hs[z as usize - 1] = e;
            }
            let mut nt = ZoneNotice::new(
                "landuse-high-school-enrollment",
                NoticeKind::Estimate,
                Severity::Info,
                format!(
                    "HSENROLL is grades 9 to 12 enrollment at public and private schools, placed in the zone that \
                     contains each school: {inside} schools inside a zone, {nearest} in a region county but outside every \
                     zone polygon (moved to the zone with the nearest centroid), {outside} outside the region. Ungraded \
                     and adult students are not counted, as in MTC's 2015 data."
                ),
            )
            .columns(&["HSENROLL"]);
            for s in inputs.school_sources {
                nt = nt.source(s.clone());
            }
            push_notice(&mut notices, nt);
        }
        None => push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-high-school-missing",
                NoticeKind::DataGap,
                Severity::Warning,
                "No school data were supplied, so HSENROLL is zero and the high school destination size term has \
                 nothing to draw on.",
            )
            .columns(&["HSENROLL"]),
        ),
    }
    match inputs.colleges {
        Some(points) => {
            let (sums, inside, nearest, outside) = assign_points(zs, points);
            for (z, e) in sums {
                coll[z as usize - 1] = e;
            }
            let mut nt = ZoneNotice::new(
                "landuse-college-enrollment",
                NoticeKind::Estimate,
                Severity::Info,
                format!(
                    "COLLFTE is full-time and COLLPTE part-time fall enrollment (headcounts, as MTC defines them). \
                     IPEDS gives one address and one count per institution, so each college is placed, with all its \
                     students, in the zone that contains that address, whatever campuses it has: {inside} inside a \
                     zone, {nearest} moved to the nearest zone, {outside} outside the region. A college based outside \
                     the region adds nothing here, even if it has a campus inside."
                ),
            )
            .columns(&["COLLFTE", "COLLPTE"]);
            for s in inputs.school_sources {
                nt = nt.source(s.clone());
            }
            push_notice(&mut notices, nt);
        }
        None => push_notice(
            &mut notices,
            ZoneNotice::new(
                "landuse-college-missing",
                NoticeKind::DataGap,
                Severity::Warning,
                "No college data were supplied, so COLLFTE and COLLPTE are zero.",
            )
            .columns(&["COLLFTE", "COLLPTE"]),
        ),
    }

    // District, superdistrict, county.
    let mut tracts: Vec<&str> = zs.zones.iter().map(|z| z.tract_geoid()).collect();
    tracts.dedup();
    let mut rows = Vec::with_capacity(n);
    let mut floored = 0usize;
    let mut capped = 0usize;
    for (i, z) in zs.zones.iter().enumerate() {
        let totacre = z.land_acres();
        let (mut res, mut ci) = developed_acres(z);
        let p = pop[i];
        if res + ci <= 0.0 {
            floored += 1;
            if p.households > 0 {
                res = totacre;
            } else {
                ci = totacre;
            }
        }
        // Block land areas are 2020 values and the block group's land area
        // is current, so the blocks can add up to more land than the zone
        // has. Developed acres are then scaled to the zone's land acres,
        // keeping the split. (The small factor keeps rounding in the sum
        // from counting as an excess.)
        if res + ci > totacre * (1.0 + 1e-9) {
            capped += 1;
            let k = totacre / (res + ci);
            res *= k;
            ci *= k;
        }
        // Each column is written to four decimals. Rounding the two uses
        // separately can lift their sum a ten-thousandth of an acre above
        // the rounded land acres; the commercial side then gives it up.
        let total = round_to(totacre, 4);
        let resacre = round_to(res, 4).min(total);
        let mut ciacre = round_to(ci, 4);
        if resacre + ciacre > total {
            ciacre = round_to(total - resacre, 4);
        }
        let dev = resacre + ciacre;
        let density = if dev > 0.0 {
            (p.persons as f64 + 2.5 * totemp[i] as f64) / dev
        } else {
            0.0
        };
        let prkcst = 0.0;
        let district = tracts
            .binary_search(&z.tract_geoid())
            .expect("tract listed") as u32
            + 1;
        let county: u32 = z
            .county_geoid()
            .parse()
            .map_err(|_| Error::new(format!("{} is not a county code", z.county_geoid())))?;
        rows.push(LandUseRow {
            TAZ: z.zone_id,
            DISTRICT: district,
            SD: district,
            COUNTY: county,
            TOTHH: p.households,
            TOTPOP: p.persons,
            TOTACRE: round_to(totacre, 4),
            RESACRE: resacre,
            CIACRE: ciacre,
            TOTEMP: totemp[i],
            AGE0519: p.persons_5_19,
            RETEMPN: emp[i][0],
            FPSEMPN: emp[i][1],
            HEREMPN: emp[i][2],
            OTHEMPN: emp[i][3],
            AGREMPN: emp[i][4],
            MWTEMPN: emp[i][5],
            PRKCST: prkcst,
            OPRKCST: 0.0,
            area_type: area_type(density),
            HSENROLL: round_to(hs[i], 4),
            COLLFTE: round_to(coll[i].0, 4),
            COLLPTE: round_to(coll[i].1, 4),
            TOPOLOGY: 1,
            TERMINAL: round_to(terminal_time(density, totemp[i] as f64, ciacre, prkcst), 5),
            area_type_density: density,
        });
    }

    // Fixed notices.
    let totacre: f64 = rows.iter().map(|r| r.TOTACRE).sum();
    let resacre: f64 = rows.iter().map(|r| r.RESACRE).sum();
    let ciacre: f64 = rows.iter().map(|r| r.CIACRE).sum();
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-developed-acres",
            NoticeKind::Estimate,
            Severity::Warning,
            format!(
                "No nationwide public source gives residential and commercial acres. RESACRE and CIACRE are estimated \
                 from 2020 census blocks: a block's whole land area counts as developed when it has residents, housing \
                 units, or LODES jobs, split between residential and commercial-industrial by its residents and jobs \
                 (one resident weighs the same as one job; a block with homes and no residents counts one per housing \
                 unit). In MTC's own table a job takes 0.69 times the land of a resident and 0.25 times the land of a \
                 household, so residents are the closer match. Blocks with no residents, homes, or jobs count as \
                 undeveloped. Large rural blocks with a few homes count entirely, so rural developed acres run high and \
                 rural densities low. Region totals: {resacre:.0} residential and {ciacre:.0} commercial-industrial \
                 acres of {totacre:.0} land acres ({:.1} percent developed). {floored} zones had no residents, housing \
                 units, or jobs in any block; their whole land area is counted (as residential if they have households, \
                 otherwise commercial-industrial) so the model's density measures have a denominator. In {capped} zones \
                 the blocks' land added up to more than the block group's land area (block areas are 2020 values, \
                 block-group areas are current), and developed acres are scaled down to the land acres. Where the \
                 estimate counts most land as developed, \
                 densities are close to gross densities per land acre. The borrowed model treats area types 4 \
                 (suburban) and 5 (rural) alike in every expression, so the estimate matters through the density \
                 index, terminal time, and the CBD (area type 0 or 1) and urban (0 to 3) tests, which depend mostly \
                 on small, fully built blocks.",
                if totacre > 0.0 { 100.0 * (resacre + ciacre) / totacre } else { 0.0 }
            ),
        )
        .columns(&["RESACRE", "CIACRE"])
        .source(format!(
            "U.S. Census Bureau, {} TIGER/Line 2020 tabulation blocks (ALAND20, POP20, HOUSING20)",
            zs.block_year
        ))
        .source(MTC_FULL_TABLE_SOURCE),
    );
    let at = {
        let mut c = [0usize; 6];
        for r in &rows {
            c[r.area_type as usize] += 1;
        }
        c
    };
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-area-type",
            NoticeKind::Estimate,
            Severity::Info,
            format!(
                "area_type follows MTC's definition from each zone's own density (TOTPOP + 2.5 x TOTEMP) per developed \
                 acre (RESACRE + CIACRE), so it inherits the developed-acres estimate. Zones by type: {}. Applied to \
                 MTC's own zones, this formula reproduces the published type in 20 of the 25 zones of ActivitySim's \
                 example and in 899 of the 1,454 zones of MTC's full table (62 percent); where it differs it gives a \
                 denser type in 440 zones and a less dense one in 115. MTC's published types do not all follow from a \
                 zone's own density, so a type here can differ from the one MTC would assign. The donor's \
                 rural_threshold of 6 means no zone is ever treated as rural (area_type > 6 is never true), as in the \
                 borrowed model.",
                at.iter()
                    .enumerate()
                    .map(|(k, c)| format!("{c} {} ({k})", AREA_TYPE_NAMES[k]))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
        .columns(&["area_type"])
        .source(AREA_TYPE_SOURCE)
        .source(MTC_FULL_TABLE_SOURCE),
    );
    let high: Vec<&LandUseRow> = rows
        .iter()
        .filter(|r| r.TERMINAL > MTC_HIGHEST_PRICED_TERMINAL)
        .collect();
    // The highest, and the lowest zone number on a tie.
    let top = high.iter().fold(None::<&LandUseRow>, |best, r| match best {
        Some(b) if b.TERMINAL >= r.TERMINAL => Some(b),
        _ => Some(r),
    });
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-terminal-time",
            NoticeKind::Estimate,
            if high.is_empty() {
                Severity::Info
            } else {
                Severity::Warning
            },
            format!(
                "TERMINAL (minutes to park and walk at each end of an auto trip) follows MTC's formula. With parking \
                 cost zero in every zone it reduces to 0.8974 + 0.0171712 x area-type density, which has no upper \
                 limit. {} zones come out above {MTC_HIGHEST_PRICED_TERMINAL} minutes, the most MTC's table gives any \
                 zone with paid parking{}. MTC fitted this no-parking-cost formula on Bay Area zones where it gives a \
                 median of 1.3 minutes and under 4.6 minutes in 99 percent of zones. A denser zone lies beyond the \
                 densities the formula was fitted on, and its terminal time makes driving there look slower than MTC's \
                 table would for a zone that dense (tour mode choice weighs terminal time at 4 times in-vehicle time). \
                 No cap is applied. Enter parking costs for dense zones to move them to MTC's paid-parking formula.",
                high.len(),
                match top {
                    Some(r) => format!(" (highest: zone {}, {:.1} minutes)", r.TAZ, r.TERMINAL),
                    None => String::new(),
                }
            ),
        )
        .columns(&["TERMINAL"])
        .source(TERMINAL_SOURCE)
        .source(MTC_FULL_TABLE_SOURCE),
    );
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-parking-cost",
            NoticeKind::Default,
            Severity::Warning,
            "No nationwide public source gives parking prices, so PRKCST (long-term, peak) and OPRKCST (short-term, \
             off-peak) are zero in every zone. Auto trips to places where drivers do pay to park are made to look \
             cheaper than they are. Enter local hourly rates in year-2000 cents, MTC's unit, where parking is priced.",
        )
        .columns(&["PRKCST", "OPRKCST"])
        .source("MTC TazData definitions (github.com/BayAreaMetro/modeling-website/wiki/TazData, read 2026-11-15)"),
    );
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-topology",
            NoticeKind::Default,
            Severity::Warning,
            "TOPOLOGY is 1 (flat) in every zone. MTC codes 1 flat, 2 in between, 3 steep and publishes no method to \
             derive it. Mode choice multiplies it into walk, bicycle, and walk-to-transit time at the destination, so \
             hilly zones will draw more walking and cycling than they should.",
        )
        .columns(&["TOPOLOGY"])
        .source("MTC TazData definitions (github.com/BayAreaMetro/modeling-website/wiki/TazData, read 2026-11-15)"),
    );
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-district",
            NoticeKind::Decision,
            Severity::Info,
            format!(
                "DISTRICT and SD (MTC's superdistrict, which SD duplicates) are the census tract, numbered 1 to {} in \
                 GEOID order. No model expression reads either column; tracts nest inside counties and give a summary \
                 geography between zone and county.",
                tracts.len()
            ),
        )
        .columns(&["DISTRICT", "SD"]),
    );
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "landuse-county-code",
            NoticeKind::Decision,
            Severity::Info,
            "COUNTY is the five-digit county FIPS code as a number (for example 50007). The borrowed model tests it \
             for equality with Bay Area county codes 1 to 9 (auto ownership constants for San Francisco, Solano, Napa, \
             Sonoma, and Marin; free parking constants for San Francisco, Santa Clara, and Alameda). Every FIPS code is \
             1001 or more, so every one of those constants is off and each zone takes the model's base county value.",
        )
        .columns(&["COUNTY"]),
    );

    Ok(LandUseTable {
        rows,
        notices,
        geoids: zs.zones.iter().map(|z| z.geoid.clone()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::tests::ll;
    use crate::zones::build_zone_system;
    use crate::zones::tests::{fixture, region};

    #[test]
    fn area_type_thresholds_and_terminal_formula() {
        assert_eq!(area_type(0.0), 5);
        assert_eq!(area_type(5.999), 5);
        assert_eq!(area_type(6.0), 4);
        assert_eq!(area_type(29.9), 4);
        assert_eq!(area_type(30.0), 3);
        assert_eq!(area_type(55.0), 2);
        assert_eq!(area_type(100.0), 1);
        assert_eq!(area_type(299.99), 1);
        assert_eq!(area_type(300.0), 0);
        // prototype_mtc zone 1: TOTPOP 82, TOTEMP 27318, RESACRE 1.0,
        // CIACRE 15.0, PRKCST 284.01965 > 0, TERMINAL 5.89564.
        let d = (82.0 + 2.5 * 27318.0) / 16.0;
        let t = terminal_time(d, 27318.0, 15.0, 284.01965);
        assert!((t - 5.89564).abs() < 5e-6, "{t}");
        assert_eq!(area_type(d), 0);
        // Zone 2: TOTEMP 42078, CIACRE 24.79297, TERMINAL 5.84871.
        let t2 = terminal_time(0.0, 42078.0, 24.79297, 269.6431);
        assert!((t2 - 5.84871).abs() < 5e-6, "{t2}");
        // Without parking cost: 0.8974158 + 0.0171712 x density.
        assert!((terminal_time(10.0, 5.0, 0.0, 0.0) - (0.8974158 + 0.171712)).abs() < 1e-12);
        // The no-parking-cost branch, the only one this app uses, against
        // three zones of MTC's full table with PRKCST 0 (TOTPOP, TOTEMP,
        // RESACRE, CIACRE, published TERMINAL): zones 1075, 117, and 115,
        // the last being the highest value in the table.
        for (pop, emp, res, ci, published) in [
            (2671.0, 898.0, 134.0, 58.0, 1.33707),
            (4593.0, 680.0, 35.0, 9.0, 3.35329),
            (2411.0, 23904.0, 17.3551, 26.0, 25.52083),
        ] {
            let d: f64 = (pop + 2.5 * emp) / (res + ci);
            let t = terminal_time(d, emp, ci, 0.0);
            assert!((t - published).abs() < 2e-5, "{t} against {published}");
        }
        // The parking dummy picks the branch: the same zone with a parking
        // cost uses employment density, not area-type density.
        assert!(
            (terminal_time(1000.0, 898.0, 58.0, 1.0) - terminal_time(0.0, 898.0, 58.0, 1.0)).abs()
                < 1e-12
        );
        assert!(terminal_time(1000.0, 898.0, 58.0, 0.0) > 18.0);
    }

    fn acs_fixture() -> AcsData {
        use tm_data::acs::{AcsColumn, AcsRow, AcsSource, AcsTable};
        use tm_data::vintage::Vintage;
        let cols = |ids: &[&str]| -> Vec<AcsColumn> {
            ids.iter()
                .map(|id| AcsColumn {
                    id: id.to_string(),
                    label: String::new(),
                    indent: 0,
                })
                .collect()
        };
        let row = |g: &str, v: &[i64]| AcsRow {
            geo_id: format!("1500000US{g}"),
            estimates: v.iter().map(|&x| AcsValue::Int(x)).collect(),
            moes: v.iter().map(|_| AcsValue::Int(0)).collect(),
        };
        let age_ids: Vec<String> = (1..=49).map(|i| format!("B01001_{i:03}")).collect();
        let age_refs: Vec<&str> = age_ids.iter().map(String::as_str).collect();
        let age_row = |g: &str, total: i64, kid: i64| {
            let mut v = vec![0i64; 49];
            v[0] = total;
            for c in [4usize, 5, 6, 7, 28, 29, 30, 31] {
                v[c - 1] = kid;
            }
            v[1] = 999; // B01001_002, not used
            row(g, &v)
        };
        AcsData {
            vintage: Vintage::span(2095, 2099),
            source: AcsSource::SummaryFile,
            tables: vec![
                AcsTable {
                    table_id: "B11001".into(),
                    title: String::new(),
                    universe: String::new(),
                    vintage: Vintage::span(2095, 2099),
                    columns: cols(&["B11001_001", "B11001_002"]),
                    rows: vec![
                        row("500070001001", &[20, 15]),
                        row("500070001002", &[0, 0]),
                        row("500070001003", &[2, 2]),
                    ],
                    obtained_by: String::new(),
                },
                AcsTable {
                    table_id: "B01001".into(),
                    title: String::new(),
                    universe: String::new(),
                    vintage: Vintage::span(2095, 2099),
                    columns: cols(&age_refs),
                    rows: vec![
                        age_row("500070001001", 45, 1),
                        age_row("500070001002", 3, 0),
                        age_row("500070001003", 5, 0),
                    ],
                    obtained_by: String::new(),
                },
            ],
        }
    }

    fn jobs_fixture() -> JobsByBlock {
        use tm_data::lodes::{LodesRow, LodesTable};
        let mut columns = vec!["C000".to_string()];
        columns.extend((1..=20).map(|i| format!("CNS{i:02}")));
        let mut v1 = vec![0i64; 21];
        v1[0] = 10;
        v1[7] = 6; // CNS07 retail
        v1[16] = 4; // CNS16 health
        let mut v2 = vec![0i64; 21];
        v2[0] = 50;
        v2[5] = 30; // CNS05 manufacturing
        v2[20] = 20; // CNS20 public administration
        let mut v0 = vec![0i64; 21];
        v0[0] = 3;
        v0[1] = 3; // CNS01 agriculture, in the water block group
        let t = LodesTable {
            geocode_column: "w_geocode".into(),
            columns,
            rows: vec![
                LodesRow {
                    geocode: "500070001000000".into(),
                    values: v0,
                },
                LodesRow {
                    geocode: "500070001001000".into(),
                    values: v1,
                },
                LodesRow {
                    geocode: "500070001002000".into(),
                    values: v2,
                },
            ],
            create_dates: vec![],
        };
        JobsByBlock::from_tables(&[(&t, "Vermont 2099".into())]).unwrap()
    }

    fn school(id: &str, p: LonLat, county: &str, e: f64, pt: f64) -> EnrollmentPoint {
        EnrollmentPoint {
            id: id.into(),
            name: id.into(),
            location: p,
            county_geoid: county.into(),
            enrollment: e,
            part_time: pt,
        }
    }

    #[test]
    fn builds_rows_from_constructed_inputs() {
        let (bgs, blocks, _) = fixture();
        let jobs = jobs_fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        let acs = acs_fixture();
        let schools = vec![
            school("A", ll(-72.995, 44.005), "50007", 400.0, 0.0),
            // In the region county but outside every zone: nearest centroid.
            school("B", ll(-72.940, 44.005), "50007", 100.0, 0.0),
            // Another county: left out.
            school("C", ll(-72.905, 44.005), "50011", 999.0, 0.0),
        ];
        let colleges = vec![school("U", ll(-72.985, 44.005), "50007", 1200.0, 300.0)];
        let srcs = vec!["test source 2099".to_string()];
        let lu = build_land_use(
            &zs,
            &LandUseInputs {
                acs: Some(&acs),
                population: None,
                jobs: Some(&jobs),
                high_schools: Some(&schools),
                colleges: Some(&colleges),
                school_sources: &srcs,
            },
        )
        .unwrap();
        assert_eq!(lu.rows.len(), 4);
        let r1 = &lu.rows[0];
        assert_eq!((r1.TAZ, r1.COUNTY, r1.DISTRICT, r1.SD), (1, 50007, 1, 1));
        assert_eq!((r1.TOTHH, r1.TOTPOP, r1.AGE0519), (20, 45, 8));
        assert_eq!((r1.TOTEMP, r1.RETEMPN, r1.HEREMPN), (10, 6, 4));
        assert_eq!(r1.HSENROLL, 400.0);
        // Developed acres in zone 1: block 000 (30 residents, 10 jobs,
        // 400,000 m2) is three quarters residential; block 001 (10
        // residents, 400,000 m2) is residential; block 002 (nothing) is
        // undeveloped.
        let a = 400_000.0 / M2_PER_ACRE;
        assert!(
            (r1.RESACRE - round_to(a * 0.75 + a, 4)).abs() < 1e-9,
            "{}",
            r1.RESACRE
        );
        assert!((r1.CIACRE - round_to(a * 0.25, 4)).abs() < 1e-9);
        let d = (45.0 + 2.5 * 10.0) / (r1.RESACRE + r1.CIACRE);
        assert_eq!(r1.area_type, area_type(d));
        assert!((r1.TERMINAL - round_to(0.8974158 + 0.0171712 * d, 5)).abs() < 1e-12);
        // Zone 2: jobs only, all commercial; the college is here.
        let r2 = &lu.rows[1];
        assert_eq!((r2.TOTEMP, r2.MWTEMPN, r2.OTHEMPN), (50, 30, 20));
        assert_eq!(r2.RESACRE, 0.0);
        assert!((r2.CIACRE - round_to(1_000_000.0 / M2_PER_ACRE, 4)).abs() < 1e-9);
        assert_eq!((r2.COLLFTE, r2.COLLPTE), (1200.0, 300.0));
        // Zone 4: no units, no jobs in blocks, but the water block's 3 farm
        // jobs moved here; the whole land area is counted as developed.
        let r4 = &lu.rows[3];
        assert_eq!((r4.TOTEMP, r4.AGREMPN), (3, 3));
        assert_eq!(r4.CIACRE, r4.TOTACRE);
        assert_eq!(r4.HSENROLL, 100.0, "school B goes to the nearest centroid");
        // Totals are conserved.
        assert_eq!(lu.total(|r| r.TOTEMP as f64), 63.0);
        assert_eq!(lu.total(|r| r.HSENROLL), 500.0);
        // Zone 3 has seasonal homes only: residential acres from those blocks.
        assert!(lu.rows[2].RESACRE > 0.0 && lu.rows[2].CIACRE == 0.0);
        // Every zone has a developed-acre denominator and parking cost zero.
        assert!(lu.rows.iter().all(|r| r.RESACRE + r.CIACRE > 0.0));
        assert!(lu.rows.iter().all(|r| r.PRKCST == 0.0 && r.TOPOLOGY == 1));
        let ids: Vec<&str> = lu.notices.iter().map(|n| n.id.as_str()).collect();
        for want in [
            "landuse-parking-cost",
            "landuse-topology",
            "landuse-developed-acres",
            "landuse-area-type",
            "landuse-county-code",
            "landuse-employment-gaps",
            "landuse-high-school-enrollment",
        ] {
            assert!(ids.contains(&want), "missing {want}: {ids:?}");
        }
        let hs = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-high-school-enrollment")
            .unwrap();
        assert!(
            hs.message
                .contains("1 schools inside a zone, 1 in a region county"),
            "{}",
            hs.message
        );
        assert_eq!(hs.sources, srcs);
        // No zone here is above MTC's highest priced terminal time.
        let tt = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-terminal-time")
            .unwrap();
        assert_eq!(tt.severity, Severity::Info);
        assert!(
            tt.message.contains("0 zones come out above 5.9 minutes"),
            "{}",
            tt.message
        );
        let emp = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-employment-source")
            .unwrap();
        assert!(
            emp.message
                .contains("not scaled down to the jobs held by people who live in the region")
        );
        let col = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-college-enrollment")
            .unwrap();
        assert!(
            col.message
                .contains("one address and one count per institution")
        );
        assert!(!col.message.contains("each campus"));
        assert!(lu.notices.iter().all(|n| !n.message.contains("  ")));
        let at = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-area-type")
            .unwrap();
        assert!(
            at.message.contains("899 of the 1,454 zones"),
            "{}",
            at.message
        );
    }

    /// With parking cost zero everywhere, a dense zone's terminal time runs
    /// past anything MTC's table gives a priced zone. The notice counts
    /// such zones and names the highest.
    #[test]
    fn terminal_time_notice_counts_zones_beyond_the_priced_range() {
        let (bgs, blocks, _) = fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        // Zone 1 has 800,000 m2 (197.6843 acres) of developed land. 60,000
        // residents put its area-type density at 303.5142 and its terminal
        // time at 0.8974158 + 0.0171712 x 303.5142 = 6.10912 minutes.
        let mut synth = BTreeMap::new();
        synth.insert(
            1,
            PopulationTotals {
                households: 25_000,
                persons: 60_000,
                persons_5_19: 0,
            },
        );
        let lu = build_land_use(
            &zs,
            &LandUseInputs {
                population: Some(&synth),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            (lu.rows[0].TERMINAL - 6.10912).abs() < 2e-5,
            "{}",
            lu.rows[0].TERMINAL
        );
        assert_eq!(lu.rows[0].area_type, 0);
        let tt = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-terminal-time")
            .unwrap();
        assert_eq!(tt.severity, Severity::Warning);
        assert!(
            tt.message.contains("1 zones come out above 5.9 minutes")
                && tt.message.contains("(highest: zone 1, 6.1 minutes)"),
            "{}",
            tt.message
        );
        assert!(tt.message.contains("No cap is applied"));
    }

    /// Developed acres never exceed the zone's land acres. In Chittenden
    /// County three zones did before the cap, because block land areas are
    /// 2020 values and block-group land areas are current (zone 3: 336.9
    /// developed against 327.5 land acres, measured 2026-11-15).
    #[test]
    fn developed_acres_are_capped_at_land_acres() {
        let (mut bgs, blocks, _) = fixture();
        let jobs = jobs_fixture();
        // Block group 1001's blocks with residents or jobs cover 800,000 m2;
        // say its current land area is 700,000 m2.
        bgs.features[1].land_area_m2 = 700_000;
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        let acs = acs_fixture();
        let lu = build_land_use(
            &zs,
            &LandUseInputs {
                acs: Some(&acs),
                jobs: Some(&jobs),
                ..Default::default()
            },
        )
        .unwrap();
        let r1 = &lu.rows[0];
        assert!((r1.TOTACRE - round_to(700_000.0 / M2_PER_ACRE, 4)).abs() < 1e-9);
        assert!(
            r1.RESACRE + r1.CIACRE <= r1.TOTACRE + 1e-9,
            "{} + {} developed acres in {} land acres",
            r1.RESACRE,
            r1.CIACRE,
            r1.TOTACRE
        );
        // The whole zone counts as developed (to the rounding of two
        // four-decimal columns), in the uncapped proportions.
        assert!((r1.RESACRE + r1.CIACRE - r1.TOTACRE).abs() < 1.5e-4);
        let a = 400_000.0 / M2_PER_ACRE;
        let (res, ci) = (a * 0.75 + a, a * 0.25);
        assert!((r1.RESACRE / r1.CIACRE - res / ci).abs() < 1e-3);
        // Every other zone is as before, and the notice counts the one.
        assert!(
            lu.rows
                .iter()
                .all(|r| r.RESACRE + r.CIACRE <= r.TOTACRE + 1e-9)
        );
        let n = lu
            .notices
            .iter()
            .find(|n| n.id == "landuse-developed-acres")
            .unwrap();
        assert!(
            n.message
                .contains("In 1 zones the blocks' land added up to more"),
            "{}",
            n.message
        );
    }

    /// A fully developed zone: rounding each use to four decimals must not
    /// push the two above the rounded land acres. With 250,009 m2
    /// residential and 750,007 m2 commercial, the parts round to 61.7786
    /// and 185.3308 acres (247.1094 together) and the whole to 247.1093.
    /// The live Chittenden build met this in a zone with every block in use.
    #[test]
    fn rounding_does_not_push_developed_acres_above_land_acres() {
        use tm_data::lodes::{LodesRow, LodesTable};
        let (mut bgs, mut blocks, _) = fixture();
        bgs.features[4].land_area_m2 = 250_009 + 750_007;
        blocks.blocks[7].land_area_m2 = 250_009;
        blocks.blocks[7].population = 10;
        blocks.blocks[8].land_area_m2 = 750_007;
        let mut columns = vec!["C000".to_string()];
        columns.extend((1..=20).map(|i| format!("CNS{i:02}")));
        let mut v = vec![0i64; 21];
        v[0] = 5;
        v[7] = 5;
        let t = LodesTable {
            geocode_column: "w_geocode".into(),
            columns,
            rows: vec![LodesRow {
                geocode: "500070001004001".into(),
                values: v,
            }],
            create_dates: vec![],
        };
        let jobs = JobsByBlock::from_tables(&[(&t, "Vermont 2099".into())]).unwrap();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        let acs = acs_fixture();
        let lu = build_land_use(
            &zs,
            &LandUseInputs {
                acs: Some(&acs),
                jobs: Some(&jobs),
                ..Default::default()
            },
        )
        .unwrap();
        let r = &lu.rows[3];
        assert_eq!(r.TOTACRE, 247.1093);
        assert_eq!(r.RESACRE, 61.7786);
        assert!(
            r.RESACRE + r.CIACRE <= r.TOTACRE + 1e-9,
            "{} + {} against {}",
            r.RESACRE,
            r.CIACRE,
            r.TOTACRE
        );
        assert!((r.CIACRE - 185.3307).abs() < 1e-9, "{}", r.CIACRE);
    }

    /// A block where people live in group quarters (a dormitory, barracks,
    /// or prison has residents but no housing units) is developed land.
    #[test]
    fn group_quarters_blocks_count_as_developed() {
        let (bgs, mut blocks, _) = fixture();
        // Block group 1004: 600 residents and no housing units on 250,000 m2,
        // and an empty 750,000 m2 block.
        blocks.blocks[7].population = 600;
        let zs = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        let (res, ci) = developed_acres(&zs.zones[3]);
        assert!((res - 250_000.0 / M2_PER_ACRE).abs() < 1e-9, "{res}");
        assert_eq!(ci, 0.0);
    }

    #[test]
    fn synthetic_population_wins_and_is_checked() {
        let (bgs, blocks, _) = fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        let acs = acs_fixture();
        let mut synth = BTreeMap::new();
        synth.insert(
            3,
            PopulationTotals {
                households: 7,
                persons: 15,
                persons_5_19: 4,
            },
        );
        let lu = build_land_use(
            &zs,
            &LandUseInputs {
                acs: Some(&acs),
                population: Some(&synth),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (lu.rows[2].TOTHH, lu.rows[2].TOTPOP, lu.rows[2].AGE0519),
            (7, 15, 4)
        );
        // Zones the synthetic population leaves out get zeros, not ACS values.
        assert_eq!(lu.rows[0].TOTHH, 0);
        assert!(
            lu.notices
                .iter()
                .any(|n| n.id == "landuse-employment-missing")
        );
        synth.insert(9, PopulationTotals::default());
        let e = build_land_use(
            &zs,
            &LandUseInputs {
                population: Some(&synth),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(e.to_string().contains("zone 9"), "{e}");
        assert!(build_land_use(&zs, &LandUseInputs::default()).is_err());
    }
}

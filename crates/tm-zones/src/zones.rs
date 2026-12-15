//! The zone system: one zone per census block group in the region's
//! counties, numbered 1 to N in GEOID order.
//!
//! Rules:
//!
//! - **Water-only block groups are dropped.** A block group with no land
//!   (`ALAND` = 0) has no residents by definition, and a zone with no land
//!   would divide by zero in the model's density measures (`TOTACRE` and
//!   `RESACRE + CIACRE` are denominators in `annotate_landuse.csv` and the
//!   mode choice preprocessors). Any jobs LODES places in a dropped block
//!   group move to the zone whose centroid is nearest the job block, and a
//!   notice gives the count.
//! - **Block groups with land but no people, housing, or jobs are kept.**
//!   They generate and attract no trips (every size term is zero), they keep
//!   the zone map a complete tiling of the region's land, and they keep the
//!   one-to-one link between zones and Census block groups that ACS controls
//!   and the synthetic population rely on. The cost is one row and column in
//!   each skim. A notice gives the count.
//! - **Centroids** are the mean of the 2020 block internal points weighted
//!   by people plus jobs (2020 Census `POP20` plus LODES jobs, one each).
//!   Fallbacks, in order: housing units (seasonal homes with no residents),
//!   block land area, and the block group's Census internal point. A weighted
//!   mean that falls outside the zone (a zone wrapped around a lake) is moved
//!   to the nearest weighted block point that is itself inside the zone.
//! - **Urban share.** Each zone carries the share of its 2020 population
//!   living in blocks the Census Bureau classed as urban in 2020 (`UR20`),
//!   for steps that need an urban or rural class that does not rest on the
//!   developed-acres estimate. See [`Zone::urban_population_share`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::lodes::{LodesRegion, LodesTable};
use tm_data::provenance::Severity;
use tm_data::region::{LonLat, Region};
use tm_data::tiger::{BlockTable, Boundaries, TigerLayer};

use crate::error::{Error, Result};
use crate::geom::{
    BBox, LocalProjection, M2_PER_ACRE, Polygon, multipolygon_contains, polygons_from_rings,
};
use crate::notice::{NoticeKind, ZoneNotice, push_notice};

/// Jobs by 2020 census block from LODES workplace area characteristics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobsByBlock {
    /// Count columns in file order (`C000`, `CA01`, ..., `CNS01`, ...).
    pub columns: Vec<String>,
    /// Block GEOID to counts, in GEOID order.
    pub blocks: BTreeMap<String, Vec<i64>>,
    /// Data year of each state's file, for example `["Vermont 2024"]`.
    pub years: Vec<String>,
}

impl JobsByBlock {
    /// From the WAC block tables of every state in a LODES request.
    pub fn from_lodes(lodes: &LodesRegion) -> Result<Self> {
        let tables: Vec<(&LodesTable, String)> = lodes
            .states
            .iter()
            .map(|s| (&s.wac_blocks, format!("{} {}", s.state.name(), s.year)))
            .collect();
        Self::from_tables(&tables)
    }

    /// From WAC block tables with a label for each (state and year).
    pub fn from_tables(tables: &[(&LodesTable, String)]) -> Result<Self> {
        let mut columns: Option<Vec<String>> = None;
        let mut blocks = BTreeMap::new();
        let mut years = Vec::new();
        for (t, label) in tables {
            match &columns {
                None => columns = Some(t.columns.clone()),
                Some(c) if *c != t.columns => {
                    return Err(Error::new(format!(
                        "LODES workplace files have different columns ({label})"
                    )));
                }
                _ => {}
            }
            for r in &t.rows {
                if blocks.insert(r.geocode.clone(), r.values.clone()).is_some() {
                    return Err(Error::new(format!(
                        "block {} appears twice in the LODES workplace files",
                        r.geocode
                    )));
                }
            }
            years.push(label.clone());
        }
        Ok(Self {
            columns: columns.unwrap_or_default(),
            blocks,
            years,
        })
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    /// Total jobs (`C000`) at a block, zero if the block has no row.
    pub fn total_at(&self, block: &str) -> i64 {
        match (self.column("C000"), self.blocks.get(block)) {
            (Some(i), Some(v)) => v[i],
            _ => 0,
        }
    }

    pub fn total(&self) -> i64 {
        let Some(i) = self.column("C000") else {
            return 0;
        };
        self.blocks.values().map(|v| v[i]).sum()
    }
}

/// A 2020 census block inside a zone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZoneBlock {
    pub geoid: String,
    pub land_area_m2: i64,
    pub internal_point: LonLat,
    pub population: i64,
    pub housing_units: i64,
    /// LODES jobs (`C000`) at the block.
    pub jobs: i64,
    /// True when the Census Bureau classed the block as urban in 2020
    /// (`UR20` = `U` in the TIGER/Line block file).
    #[serde(default)]
    pub urban: bool,
}

/// A whole-number measure of a block (residents, housing units, land area).
type BlockCount = fn(&ZoneBlock) -> i64;

/// What a zone's urban share is a share of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrbanShareBasis {
    /// 2020 Census population.
    Population,
    /// 2020 Census housing units (the zone had no 2020 population).
    HousingUnits,
    /// Block land area (the zone had no 2020 population or housing units).
    LandArea,
    /// The zone has no blocks with land; its share is 0.
    None,
}

/// How a zone's centroid was placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CentroidMethod {
    /// Mean of block points weighted by 2020 population plus LODES jobs.
    PeopleAndJobs,
    /// Mean of block points weighted by 2020 housing units.
    HousingUnits,
    /// Mean of block points weighted by block land area.
    LandArea,
    /// The block group's Census internal point.
    InternalPoint,
}

impl CentroidMethod {
    pub fn describe(self) -> &'static str {
        match self {
            CentroidMethod::PeopleAndJobs => "weighted by 2020 population plus LODES jobs",
            CentroidMethod::HousingUnits => "weighted by 2020 housing units",
            CentroidMethod::LandArea => "weighted by block land area",
            CentroidMethod::InternalPoint => "Census internal point of the block group",
        }
    }
}

/// One zone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    /// 1 to N in GEOID order.
    pub zone_id: u32,
    /// 12-digit block group GEOID.
    pub geoid: String,
    pub land_area_m2: i64,
    pub water_area_m2: i64,
    /// Polygons in NAD83 degrees, as published.
    pub polygons: Vec<Polygon>,
    pub bbox: BBox,
    /// Census internal point of the block group.
    pub internal_point: LonLat,
    /// Where trips load onto the network.
    pub centroid: LonLat,
    pub centroid_method: CentroidMethod,
    /// True when the weighted mean fell outside the zone and the centroid was
    /// moved to the nearest weighted block point.
    pub centroid_moved_inside: bool,
    /// 2020 census blocks in the zone, in GEOID order.
    pub blocks: Vec<ZoneBlock>,
}

impl Zone {
    /// Five-digit county GEOID.
    pub fn county_geoid(&self) -> &str {
        &self.geoid[..5]
    }
    /// Eleven-digit tract GEOID.
    pub fn tract_geoid(&self) -> &str {
        &self.geoid[..11]
    }
    pub fn land_acres(&self) -> f64 {
        self.land_area_m2 as f64 / M2_PER_ACRE
    }
    pub fn population_2020(&self) -> i64 {
        self.blocks.iter().map(|b| b.population).sum()
    }
    pub fn housing_units_2020(&self) -> i64 {
        self.blocks.iter().map(|b| b.housing_units).sum()
    }
    pub fn jobs(&self) -> i64 {
        self.blocks.iter().map(|b| b.jobs).sum()
    }

    /// Share (0 to 1) of the zone's 2020 Census population that lived in
    /// blocks the Census Bureau classed as urban in 2020 (`UR20` = `U` in
    /// the TIGER/Line `TABBLOCK20` file). A zone with no 2020 population
    /// uses its share of housing units instead, then its share of block land
    /// area; a zone with none of the three is 0. The share comes from the
    /// Census block classification alone, so it does not inherit the bias of
    /// the developed-acres estimate. [`Zone::urban_share_basis`] says which
    /// measure was used.
    pub fn urban_population_share(&self) -> f64 {
        self.urban_share().0
    }

    /// Which measure [`Zone::urban_population_share`] is a share of.
    pub fn urban_share_basis(&self) -> UrbanShareBasis {
        self.urban_share().1
    }

    fn urban_share(&self) -> (f64, UrbanShareBasis) {
        // Integer sums in block order, so the share is exact and repeatable.
        let measures: [(UrbanShareBasis, BlockCount); 3] = [
            (UrbanShareBasis::Population, |b| b.population.max(0)),
            (UrbanShareBasis::HousingUnits, |b| b.housing_units.max(0)),
            (UrbanShareBasis::LandArea, |b| b.land_area_m2.max(0)),
        ];
        for (basis, f) in measures {
            let total: i64 = self.blocks.iter().map(f).sum();
            if total > 0 {
                let urban: i64 = self.blocks.iter().filter(|b| b.urban).map(f).sum();
                return (urban as f64 / total as f64, basis);
            }
        }
        (0.0, UrbanShareBasis::None)
    }
}

/// A block group left out of the zone system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedBlockGroup {
    pub geoid: String,
    pub water_area_m2: i64,
    pub reason: String,
}

/// The zone system for a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZoneSystem {
    pub region_name: String,
    /// TIGER/Line release year of the block-group boundaries.
    pub boundary_year: u16,
    /// TIGER/Line release year of the block file (2020 Census counts).
    pub block_year: u16,
    /// LODES files used for job weights, for example `["Vermont 2024"]`.
    pub jobs_years: Vec<String>,
    pub zones: Vec<Zone>,
    pub dropped: Vec<DroppedBlockGroup>,
    /// Job blocks that sit in a dropped or unknown block group, with the zone
    /// their jobs were moved to.
    pub moved_job_blocks: BTreeMap<String, u32>,
    pub notices: Vec<ZoneNotice>,
    /// Latitude of the local projection used for distances and simplification.
    pub projection_lat: f64,
}

impl ZoneSystem {
    pub fn len(&self) -> usize {
        self.zones.len()
    }
    pub fn is_empty(&self) -> bool {
        self.zones.is_empty()
    }

    pub fn projection(&self) -> LocalProjection {
        LocalProjection::new(self.projection_lat)
    }

    /// The zone for a block group GEOID.
    pub fn zone_by_geoid(&self, geoid: &str) -> Option<&Zone> {
        self.zones
            .binary_search_by(|z| z.geoid.as_str().cmp(geoid))
            .ok()
            .map(|i| &self.zones[i])
    }

    pub fn zone(&self, zone_id: u32) -> Option<&Zone> {
        self.zones.get((zone_id as usize).checked_sub(1)?)
    }

    /// The zone a 2020 block belongs to: its block group's zone, or the zone
    /// its jobs were moved to.
    pub fn zone_of_block(&self, block_geoid: &str) -> Option<u32> {
        if let Some(&z) = self.moved_job_blocks.get(block_geoid) {
            return Some(z);
        }
        self.zone_by_geoid(block_geoid.get(..12)?)
            .map(|z| z.zone_id)
    }

    /// The zone whose polygon contains a point. Zones are tried in ID order,
    /// so a point on a shared edge always goes to the same zone.
    pub fn locate(&self, p: LonLat) -> Option<u32> {
        self.zones
            .iter()
            .find(|z| z.bbox.contains(p) && multipolygon_contains(&z.polygons, p))
            .map(|z| z.zone_id)
    }

    /// The zone whose centroid is nearest a point (ties go to the lower ID).
    pub fn nearest_zone(&self, p: LonLat) -> Option<u32> {
        let proj = self.projection();
        let mut best: Option<(f64, u32)> = None;
        for z in &self.zones {
            let d = proj.distance_m(z.centroid, p);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, z.zone_id));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Zone-to-GEOID crosswalk as CSV: zone ID, block group, tract, county,
    /// land acres, centroid, how the centroid was placed, and the share of
    /// 2020 population in Census urban blocks with the measure it is a share
    /// of.
    pub fn crosswalk_csv(&self) -> String {
        let name = |v: serde_json::Result<serde_json::Value>| {
            v.ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default()
        };
        let mut s = String::from(
            "zone_id,geoid,tract_geoid,county_geoid,land_acres,centroid_lon,centroid_lat,centroid_method,centroid_moved_inside,urban_population_share,urban_share_basis\n",
        );
        for z in &self.zones {
            s.push_str(&format!(
                "{},{},{},{},{:.4},{:.7},{:.7},{},{},{:.4},{}\n",
                z.zone_id,
                z.geoid,
                z.tract_geoid(),
                z.county_geoid(),
                z.land_acres(),
                z.centroid.lon,
                z.centroid.lat,
                name(serde_json::to_value(z.centroid_method)),
                z.centroid_moved_inside,
                z.urban_population_share(),
                name(serde_json::to_value(z.urban_share_basis()))
            ));
        }
        s
    }
}

/// Weighted mean of block points in GEOID order, or None when every weight is zero.
fn weighted_mean(blocks: &[ZoneBlock], w: impl Fn(&ZoneBlock) -> f64) -> Option<LonLat> {
    let (mut sw, mut sx, mut sy) = (0.0, 0.0, 0.0);
    for b in blocks {
        let wi = w(b);
        if wi > 0.0 {
            sw += wi;
            sx += wi * b.internal_point.lon;
            sy += wi * b.internal_point.lat;
        }
    }
    (sw > 0.0).then(|| LonLat {
        lon: sx / sw,
        lat: sy / sw,
    })
}

/// A weight for each block when placing a centroid.
type BlockWeight = fn(&ZoneBlock) -> f64;

/// Places a zone's centroid. Returns the point, the method, and whether the
/// point was moved inside the zone.
fn place_centroid(
    polygons: &[Polygon],
    internal_point: LonLat,
    blocks: &[ZoneBlock],
    proj: &LocalProjection,
) -> (LonLat, CentroidMethod, bool) {
    let weights: [(CentroidMethod, BlockWeight); 3] = [
        (CentroidMethod::PeopleAndJobs, |b| {
            (b.population + b.jobs) as f64
        }),
        (CentroidMethod::HousingUnits, |b| b.housing_units as f64),
        (CentroidMethod::LandArea, |b| b.land_area_m2 as f64),
    ];
    for (method, w) in weights.iter() {
        let Some(mean) = weighted_mean(blocks, w) else {
            continue;
        };
        if multipolygon_contains(polygons, mean) {
            return (mean, *method, false);
        }
        // Outside the zone: the nearest block point that carries weight and
        // is inside the zone. A block point is inside its 2020 block, but
        // block-group lines are current and a few block points fall outside
        // them, so each candidate is tested.
        let mut best: Option<(f64, LonLat)> = None;
        for b in blocks.iter().filter(|b| w(b) > 0.0) {
            if !multipolygon_contains(polygons, b.internal_point) {
                continue;
            }
            let d = proj.distance_m(mean, b.internal_point);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, b.internal_point));
            }
        }
        if let Some((_, p)) = best {
            return (p, *method, true);
        }
    }
    (internal_point, CentroidMethod::InternalPoint, false)
}

/// Builds the zone system from block-group boundaries, 2020 blocks, and
/// LODES jobs by block (optional; without it centroids weight people only).
pub fn build_zone_system(
    region: &Region,
    bgs: &Boundaries,
    blocks: &BlockTable,
    jobs: Option<&JobsByBlock>,
) -> Result<ZoneSystem> {
    if bgs.layer != TigerLayer::BlockGroup {
        return Err(Error::new(
            "the zone system needs block-group boundaries".to_string(),
        ));
    }
    let mut notices = Vec::new();
    // Block groups in the region, in GEOID order.
    let mut kept_bgs = Vec::new();
    let mut dropped = Vec::new();
    for f in bgs
        .features
        .iter()
        .filter(|f| region.contains_geoid(&f.geoid))
    {
        if f.geoid.len() != 12 {
            return Err(Error::new(format!(
                "{:?} is not a 12-digit block group GEOID",
                f.geoid
            )));
        }
        if f.land_area_m2 <= 0 {
            dropped.push(DroppedBlockGroup {
                geoid: f.geoid.clone(),
                water_area_m2: f.water_area_m2,
                reason: "water only: no land area in TIGER/Line (ALAND = 0)".into(),
            });
        } else {
            kept_bgs.push(f);
        }
    }
    if kept_bgs.is_empty() {
        return Err(Error::new(format!(
            "no block group with land area in {}",
            region.name
        )));
    }
    kept_bgs.sort_by(|a, b| a.geoid.cmp(&b.geoid));

    // Projection latitude: middle of the region's block-group bounding box.
    let mut bb = BBox::empty();
    for f in &kept_bgs {
        for r in &f.rings {
            for &p in &r.points {
                bb.add(p);
            }
        }
    }
    let projection_lat = (bb.min_lat + bb.max_lat) / 2.0;
    let proj = LocalProjection::new(projection_lat);

    // A region with block groups and no blocks, or with residents and no
    // LODES row at all, is a mismatch of codes between files, not a place.
    let region_blocks = || {
        blocks
            .blocks
            .iter()
            .filter(|b| region.contains_geoid(&b.geoid))
    };
    if region_blocks().next().is_none() {
        return Err(Error::new(format!(
            "no 2020 census block in the {} TIGER/Line block file matches the counties of {}, so its {} block groups \
             cannot be given residents, housing, or jobs. Block codes are 2020 Census codes. The app converts them to \
             current county codes for the states it knows changed their counties after 2020 (Connecticut, in 2022), \
             so the block file and the block-group file name this region's counties differently for a reason the \
             app does not know.",
            blocks.year,
            region.name,
            kept_bgs.len()
        )));
    }
    if let Some(j) = jobs {
        let residents: i64 = region_blocks().map(|b| b.population).sum();
        if residents > 0 && !j.blocks.keys().any(|g| region.contains_geoid(g)) {
            return Err(Error::new(format!(
                "no LODES workplace row ({}) is in the counties of {}, where {residents} people lived in 2020. A place \
                 with residents and no job at all points to a mismatch of county codes between LODES and the region, \
                 not to a place without work, so the build stops here and does not write a land-use table with zero jobs.",
                if j.years.is_empty() {
                    "no file".to_string()
                } else {
                    j.years.join(", ")
                },
                region.name
            )));
        }
    }

    // Blocks by block group.
    let mut by_bg: BTreeMap<&str, Vec<ZoneBlock>> = BTreeMap::new();
    let mut orphan_blocks: Vec<&tm_data::tiger::BlockRecord> = Vec::new();
    for b in blocks
        .blocks
        .iter()
        .filter(|b| region.contains_geoid(&b.geoid))
    {
        let jobs_here = jobs.map(|j| j.total_at(&b.geoid)).unwrap_or(0);
        let zb = ZoneBlock {
            geoid: b.geoid.clone(),
            land_area_m2: b.land_area_m2,
            internal_point: b.internal_point,
            population: b.population,
            housing_units: b.housing_units,
            jobs: jobs_here,
            urban: b.urban_rural == "U",
        };
        let bg = &b.geoid[..12.min(b.geoid.len())];
        if kept_bgs
            .binary_search_by(|f| f.geoid.as_str().cmp(bg))
            .is_ok()
        {
            by_bg.entry(bg).or_default().push(zb);
        } else {
            orphan_blocks.push(b);
        }
    }

    let mut zones = Vec::with_capacity(kept_bgs.len());
    for (i, f) in kept_bgs.iter().enumerate() {
        let polygons = polygons_from_rings(&f.rings);
        let zblocks = by_bg.remove(f.geoid.as_str()).unwrap_or_default();
        let (centroid, method, moved) =
            place_centroid(&polygons, f.internal_point, &zblocks, &proj);
        zones.push(Zone {
            zone_id: (i + 1) as u32,
            geoid: f.geoid.clone(),
            land_area_m2: f.land_area_m2,
            water_area_m2: f.water_area_m2,
            bbox: BBox::of_polygons(&polygons),
            polygons,
            internal_point: f.internal_point,
            centroid,
            centroid_method: method,
            centroid_moved_inside: moved,
            blocks: zblocks,
        });
    }

    let mut zs = ZoneSystem {
        region_name: region.name.clone(),
        boundary_year: bgs.year,
        block_year: blocks.year,
        jobs_years: jobs.map(|j| j.years.clone()).unwrap_or_default(),
        zones,
        dropped,
        moved_job_blocks: BTreeMap::new(),
        notices: Vec::new(),
        projection_lat,
    };

    // Jobs in blocks whose block group is not a zone: move to the nearest
    // zone centroid. The block's internal point is used when the block file
    // has it, otherwise the dropped block group's internal point.
    let mut moved_jobs = 0i64;
    let mut unplaced_jobs = 0i64;
    if let Some(j) = jobs {
        let point_of: BTreeMap<&str, LonLat> = blocks
            .blocks
            .iter()
            .map(|b| (b.geoid.as_str(), b.internal_point))
            .collect();
        let bg_point: BTreeMap<&str, LonLat> = bgs
            .features
            .iter()
            .map(|f| (f.geoid.as_str(), f.internal_point))
            .collect();
        for (block, _) in j.blocks.iter().filter(|(g, _)| region.contains_geoid(g)) {
            let bg = &block[..12.min(block.len())];
            if zs.zone_by_geoid(bg).is_some() {
                continue;
            }
            let n = j.total_at(block);
            let p = point_of
                .get(block.as_str())
                .or_else(|| bg_point.get(bg))
                .copied();
            match p.and_then(|p| zs.nearest_zone(p)) {
                Some(z) => {
                    zs.moved_job_blocks.insert(block.clone(), z);
                    moved_jobs += n;
                }
                None => unplaced_jobs += n,
            }
        }
        if unplaced_jobs > 0 {
            return Err(Error::new(format!(
                "{unplaced_jobs} LODES jobs sit in blocks with no location in the TIGER/Line block file or block-group file"
            )));
        }
    }

    // Notices.
    let n = zs.zones.len();
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "zones-definition",
            NoticeKind::Decision,
            Severity::Info,
            format!(
                "{n} zones, one per {} TIGER/Line block group with land in {}, numbered 1 to {n} in GEOID order. \
                 Block populations and housing units are 2020 Census counts from the {} TIGER/Line block file.",
                zs.boundary_year, zs.region_name, zs.block_year
            ),
        )
        .source(format!("U.S. Census Bureau, {} TIGER/Line Shapefiles, block groups", zs.boundary_year))
        .source(format!("U.S. Census Bureau, {} TIGER/Line Shapefiles, 2020 tabulation blocks (POP20, HOUSING20)", zs.block_year)),
    );
    if !zs.dropped.is_empty() {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "zones-water-only-dropped",
                NoticeKind::Decision,
                Severity::Info,
                format!(
                    "{} water-only block groups (no land area) are not zones: {}. A zone with no land would make the \
                     model's density measures divide by zero.",
                    zs.dropped.len(),
                    zs.dropped
                        .iter()
                        .map(|d| d.geoid.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        );
    }
    if moved_jobs > 0 {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "zones-jobs-moved",
                NoticeKind::DataGap,
                Severity::Warning,
                format!(
                    "LODES places {moved_jobs} jobs in {} blocks outside any zone (water-only block groups or blocks \
                     not in the block-group file). Those jobs are counted in the zone whose centroid is nearest each block.",
                    zs.moved_job_blocks.len()
                ),
            ),
        );
    }
    // Zones that take the jobs of a block outside every zone are not empty.
    let receives_jobs: std::collections::BTreeSet<u32> =
        zs.moved_job_blocks.values().copied().collect();
    let empty: Vec<&Zone> = zs
        .zones
        .iter()
        .filter(|z| {
            z.population_2020() == 0
                && z.housing_units_2020() == 0
                && z.jobs() == 0
                && !receives_jobs.contains(&z.zone_id)
        })
        .collect();
    if !empty.is_empty() {
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "zones-empty-kept",
                NoticeKind::Decision,
                Severity::Info,
                format!(
                    "{} zones have land but no 2020 residents, no housing units, and no LODES jobs: {}. They are kept so \
                     the zones cover all land and match Census block groups one to one. Whether a zone draws travel is \
                     set by the land-use table: its households come from the ACS or the synthetic population, which can \
                     differ from the 2020 count, and a school or college can sit in a zone with no residents.",
                    empty.len(),
                    empty
                        .iter()
                        .map(|z| z.geoid.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
        );
    }
    let mut by_method: BTreeMap<CentroidMethod, usize> = BTreeMap::new();
    for z in &zs.zones {
        *by_method.entry(z.centroid_method).or_default() += 1;
    }
    let moved_inside = zs.zones.iter().filter(|z| z.centroid_moved_inside).count();
    push_notice(
        &mut notices,
        ZoneNotice::new(
            "zones-centroids",
            NoticeKind::Estimate,
            Severity::Info,
            format!(
                "Zone centroids are the mean of 2020 block internal points weighted by residents plus jobs (one weight \
                 each). Zones placed this way or by a fallback: {}. {moved_inside} centroids fell outside their zone and \
                 were moved to the nearest weighted block point.",
                by_method
                    .iter()
                    .map(|(m, c)| format!("{c} {}", m.describe()))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        ),
    );
    {
        let (mut urban, mut rural, mut mixed) = (0usize, 0usize, 0usize);
        let mut by_basis: BTreeMap<UrbanShareBasis, usize> = BTreeMap::new();
        let (mut pop_urban, mut pop_all) = (0i64, 0i64);
        for z in &zs.zones {
            let share = z.urban_population_share();
            if share >= 0.9 {
                urban += 1;
            } else if share < 0.1 {
                rural += 1;
            } else {
                mixed += 1;
            }
            *by_basis.entry(z.urban_share_basis()).or_default() += 1;
            pop_all += z.population_2020();
            pop_urban += z
                .blocks
                .iter()
                .filter(|b| b.urban)
                .map(|b| b.population)
                .sum::<i64>();
        }
        let n_of = |b: UrbanShareBasis| by_basis.get(&b).copied().unwrap_or(0);
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "zones-urban-share",
                NoticeKind::Estimate,
                Severity::Info,
                format!(
                    "Each zone carries the share of its 2020 Census population living in blocks the Census Bureau \
                     classed as urban in 2020 (field UR20 of the block file). {urban} zones are 90 percent urban or more, \
                     {rural} are under 10 percent, and {mixed} are in between; {:.1} percent of the region's 2020 \
                     residents lived in urban blocks. {} zones had no 2020 residents and use their share of housing \
                     units, {} had neither and use their share of block land area, and {} have no block with land and \
                     are set to 0. The share is written to the zone crosswalk and zones.geojson. It rests on the Census \
                     block classification, not on the developed-acres estimate, so steps that need to tell urban from \
                     rural zones can use it without inheriting that estimate's bias.",
                    if pop_all > 0 {
                        100.0 * pop_urban as f64 / pop_all as f64
                    } else {
                        0.0
                    },
                    n_of(UrbanShareBasis::HousingUnits),
                    n_of(UrbanShareBasis::LandArea),
                    n_of(UrbanShareBasis::None)
                ),
            )
            .source(format!(
                "U.S. Census Bureau, {} TIGER/Line Shapefiles, 2020 tabulation blocks (UR20, POP20, HOUSING20, ALAND20)",
                zs.block_year
            )),
        );
    }
    if !orphan_blocks.is_empty() {
        let pop: i64 = orphan_blocks.iter().map(|b| b.population).sum();
        let land = orphan_blocks.iter().filter(|b| b.land_area_m2 > 0).count();
        push_notice(
            &mut notices,
            ZoneNotice::new(
                "zones-blocks-outside",
                if pop > 0 {
                    NoticeKind::DataGap
                } else {
                    NoticeKind::Info
                },
                if pop > 0 {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                format!(
                    "{} 2020 blocks ({land} with land, {pop} residents) lie in block groups that are not zones. Their \
                     residents do not weight any centroid; zone totals come from the ACS and are not affected.",
                    orphan_blocks.len()
                ),
            ),
        );
    }
    zs.notices = notices;
    Ok(zs)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::geom::tests::{ll, square};
    use tm_data::lodes::LodesRow;
    use tm_data::region::CountyFips;
    use tm_data::tiger::{BlockRecord, Feature, Ring, TIGER_COORDINATES};

    pub(crate) fn region() -> Region {
        Region::new("Test County", [CountyFips::new("50", "007").unwrap()]).unwrap()
    }

    pub(crate) fn bg(
        geoid: &str,
        rings: Vec<Ring>,
        aland: i64,
        awater: i64,
        ip: LonLat,
    ) -> Feature {
        Feature {
            geoid: geoid.into(),
            name: "Block Group".into(),
            land_area_m2: aland,
            water_area_m2: awater,
            internal_point: ip,
            rings,
            attributes: vec![],
        }
    }

    pub(crate) fn outer(points: Vec<LonLat>) -> Ring {
        Ring {
            exterior: true,
            points,
        }
    }

    pub(crate) fn block(geoid: &str, p: LonLat, aland: i64, pop: i64, hu: i64) -> BlockRecord {
        BlockRecord {
            geoid: geoid.into(),
            land_area_m2: aland,
            water_area_m2: 0,
            internal_point: p,
            population: pop,
            housing_units: hu,
            urban_rural: "U".into(),
        }
    }

    /// Four block groups in a row, each 0.01 degrees square, plus a water-only one.
    /// BG ...1001: people in the west half; BG ...1002: jobs only; BG ...1003:
    /// seasonal homes only; BG ...1004: land only; BG ...1000: water.
    pub(crate) fn fixture() -> (Boundaries, BlockTable, JobsByBlock) {
        let mk = |i: usize| square(-73.0 + 0.01 * i as f64, 44.0, 0.01);
        let bgs = Boundaries {
            layer: TigerLayer::BlockGroup,
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            prj: String::new(),
            features: vec![
                bg(
                    "500070001000",
                    vec![outer(mk(4))],
                    0,
                    1_000_000,
                    ll(-72.955, 44.005),
                ),
                bg(
                    "500070001001",
                    vec![outer(mk(0))],
                    1_000_000,
                    0,
                    ll(-72.995, 44.005),
                ),
                bg(
                    "500070001002",
                    vec![outer(mk(1))],
                    1_000_000,
                    0,
                    ll(-72.985, 44.005),
                ),
                bg(
                    "500070001003",
                    vec![outer(mk(2))],
                    1_000_000,
                    0,
                    ll(-72.975, 44.005),
                ),
                bg(
                    "500070001004",
                    vec![outer(mk(3))],
                    1_000_000,
                    0,
                    ll(-72.965, 44.005),
                ),
                bg(
                    "500110001001",
                    vec![outer(mk(9))],
                    1_000_000,
                    0,
                    ll(-72.905, 44.005),
                ),
            ],
        };
        let blocks = BlockTable {
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            blocks: vec![
                block("500070001000000", ll(-72.955, 44.005), 0, 0, 0),
                block("500070001001000", ll(-72.998, 44.002), 400_000, 30, 10),
                block("500070001001001", ll(-72.996, 44.008), 400_000, 10, 5),
                block("500070001001002", ll(-72.992, 44.005), 200_000, 0, 0),
                block("500070001002000", ll(-72.985, 44.005), 1_000_000, 0, 0),
                block("500070001003000", ll(-72.978, 44.002), 500_000, 0, 4),
                block("500070001003001", ll(-72.972, 44.008), 500_000, 0, 0),
                block("500070001004000", ll(-72.968, 44.002), 250_000, 0, 0),
                block("500070001004001", ll(-72.962, 44.008), 750_000, 0, 0),
            ],
        };
        let lodes = LodesTable {
            geocode_column: "w_geocode".into(),
            columns: vec!["C000".into(), "CNS07".into()],
            rows: vec![
                LodesRow {
                    geocode: "500070001000000".into(),
                    values: vec![3, 0],
                },
                LodesRow {
                    geocode: "500070001001000".into(),
                    values: vec![10, 10],
                },
                LodesRow {
                    geocode: "500070001002000".into(),
                    values: vec![50, 5],
                },
            ],
            create_dates: vec![],
        };
        let jobs = JobsByBlock::from_tables(&[(&lodes, "Vermont 2099".into())]).unwrap();
        (bgs, blocks, jobs)
    }

    #[test]
    fn zones_numbered_water_dropped_empty_kept() {
        let (bgs, blocks, jobs) = fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        // The other county's block group and the water one are not zones.
        let ids: Vec<(u32, &str)> = zs
            .zones
            .iter()
            .map(|z| (z.zone_id, z.geoid.as_str()))
            .collect();
        assert_eq!(
            ids,
            vec![
                (1, "500070001001"),
                (2, "500070001002"),
                (3, "500070001003"),
                (4, "500070001004")
            ]
        );
        assert_eq!(zs.dropped.len(), 1);
        assert_eq!(zs.dropped[0].geoid, "500070001000");
        // Jobs in the water block move to the nearest centroid (zone 4's).
        assert_eq!(zs.zone_of_block("500070001000000"), Some(4));
        assert_eq!(zs.zone_of_block("500070001002000"), Some(2));
        assert_eq!(zs.zone_of_block("500110001001000"), None);
        let ids: Vec<&str> = zs.notices.iter().map(|n| n.id.as_str()).collect();
        assert!(ids.contains(&"zones-water-only-dropped"), "{ids:?}");
        assert!(ids.contains(&"zones-jobs-moved"));
        // Zone 4 takes the water block group's jobs, so it is not "empty".
        assert!(!ids.contains(&"zones-empty-kept"), "{ids:?}");
        assert!(ids.contains(&"zones-urban-share"), "{ids:?}");
        assert!(zs.notices.iter().all(|n| !n.message.contains("  ")));
        assert!((zs.zones[0].land_acres() - 247.105_381_467).abs() < 1e-6);
    }

    #[test]
    fn centroids_follow_people_and_jobs_with_fallbacks() {
        let (bgs, blocks, jobs) = fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        // Zone 1: weights 30 + 10 jobs = 40 at block 000, 10 at block 001.
        let z1 = &zs.zones[0];
        assert_eq!(z1.centroid_method, CentroidMethod::PeopleAndJobs);
        let lon = (40.0 * -72.998 + 10.0 * -72.996) / 50.0;
        let lat = (40.0 * 44.002 + 10.0 * 44.008) / 50.0;
        assert_eq!(z1.centroid, ll(lon, lat));
        assert!(!z1.centroid_moved_inside);
        // Zone 2: jobs only.
        assert_eq!(zs.zones[1].centroid, ll(-72.985, 44.005));
        // Zone 3: no people or jobs, 4 housing units in one block.
        assert_eq!(zs.zones[2].centroid_method, CentroidMethod::HousingUnits);
        assert_eq!(zs.zones[2].centroid, ll(-72.978, 44.002));
        // Zone 4: land area only.
        assert_eq!(zs.zones[3].centroid_method, CentroidMethod::LandArea);
        let lon4 = (250_000.0 * -72.968 + 750_000.0 * -72.962) / 1_000_000.0;
        assert_eq!(zs.zones[3].centroid.lon, lon4);
        // Without jobs, zone 2 falls back to land area.
        let zs2 = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        assert_eq!(zs2.zones[1].centroid_method, CentroidMethod::LandArea);
        // Same inputs, same output.
        let again = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        assert_eq!(again, zs);
    }

    #[test]
    fn centroid_outside_zone_moves_to_a_block_point() {
        // A U-shaped zone: two arms joined at the bottom, people at the top of
        // each arm, so the weighted mean falls in the notch.
        let u = vec![
            ll(-73.0, 44.0),
            ll(-73.0, 44.03),
            ll(-72.99, 44.03),
            ll(-72.99, 44.01),
            ll(-72.98, 44.01),
            ll(-72.98, 44.03),
            ll(-72.97, 44.03),
            ll(-72.97, 44.0),
            ll(-73.0, 44.0),
        ];
        let bgs = Boundaries {
            layer: TigerLayer::BlockGroup,
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            prj: String::new(),
            features: vec![bg(
                "500070002001",
                vec![outer(u)],
                5,
                0,
                ll(-72.995, 44.005),
            )],
        };
        let blocks = BlockTable {
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            blocks: vec![
                block("500070002001000", ll(-72.995, 44.025), 1, 100, 40),
                block("500070002001001", ll(-72.975, 44.025), 1, 90, 40),
            ],
        };
        let zs = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        let z = &zs.zones[0];
        assert!(z.centroid_moved_inside);
        assert_eq!(z.centroid_method, CentroidMethod::PeopleAndJobs);
        // The mean is nearer the heavier west block.
        assert_eq!(z.centroid, ll(-72.995, 44.025));
        assert!(multipolygon_contains(&z.polygons, z.centroid));
    }

    /// A moved centroid is checked against the zone: 21 of the 2,903 block
    /// internal points in Chittenden County lie up to 129 m outside their
    /// 2026 block group, because block points are 2020 points and
    /// block-group lines are current (measured 2026-11-15).
    #[test]
    fn moved_centroid_is_checked_against_the_zone() {
        let u = vec![
            ll(-73.0, 44.0),
            ll(-73.0, 44.03),
            ll(-72.99, 44.03),
            ll(-72.99, 44.01),
            ll(-72.98, 44.01),
            ll(-72.98, 44.03),
            ll(-72.97, 44.03),
            ll(-72.97, 44.0),
            ll(-73.0, 44.0),
        ];
        let bgs = Boundaries {
            layer: TigerLayer::BlockGroup,
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            prj: String::new(),
            features: vec![bg(
                "500070002001",
                vec![outer(u)],
                5,
                0,
                ll(-72.995, 44.005),
            )],
        };
        // Block 002's point sits in the notch, outside the zone, and is the
        // weighted block point nearest the weighted mean.
        let blocks = BlockTable {
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            blocks: vec![
                block("500070002001000", ll(-72.995, 44.025), 1, 100, 40),
                block("500070002001001", ll(-72.975, 44.025), 1, 90, 40),
                block("500070002001002", ll(-72.985, 44.025), 1, 1, 1),
            ],
        };
        let zs = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        let z = &zs.zones[0];
        assert!(
            multipolygon_contains(&z.polygons, z.centroid),
            "centroid {:?} is outside the zone",
            z.centroid
        );
        // The nearest weighted block point that is inside the zone.
        assert_eq!(z.centroid, ll(-72.995, 44.025));
        assert!(z.centroid_moved_inside);
        // When no weighted block point is inside, the block group's own
        // internal point is used and nothing is called "moved inside".
        let only_outside = BlockTable {
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            blocks: vec![
                block("500070002001002", ll(-72.985, 44.025), 1, 5, 2),
                block("500070002001003", ll(-72.985, 44.02), 1, 5, 2),
            ],
        };
        let zs = build_zone_system(&region(), &bgs, &only_outside, None).unwrap();
        let z = &zs.zones[0];
        assert_eq!(z.centroid, ll(-72.995, 44.005));
        assert_eq!(z.centroid_method, CentroidMethod::InternalPoint);
        assert!(!z.centroid_moved_inside);
    }

    /// A region whose block groups match no block, or whose residents have
    /// no LODES job at all, is a code mismatch between files, not a real
    /// place. Connecticut was the first case: TIGER/Line block groups use
    /// the planning regions (09110 to 09190) while 2020 blocks and LODES
    /// keep the old counties (09001 to 09015). The data readers now convert
    /// its blocks (`tm_data::county_change`); the guard stays for a state
    /// they do not know about.
    #[test]
    fn refuses_a_region_with_no_blocks_or_no_job_rows() {
        let (bgs, blocks, jobs) = fixture();
        // No block matches the region's counties.
        let none = BlockTable {
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            blocks: blocks
                .blocks
                .iter()
                .cloned()
                .map(|mut b| {
                    b.geoid = b.geoid.replacen("50007", "50023", 1);
                    b
                })
                .collect(),
        };
        let e = build_zone_system(&region(), &bgs, &none, Some(&jobs))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no 2020 census block"), "{e}");
        assert!(e.contains("Connecticut"), "{e}");
        // Blocks with residents, and a LODES table with rows only elsewhere.
        let lodes = LodesTable {
            geocode_column: "w_geocode".into(),
            columns: vec!["C000".into()],
            rows: vec![LodesRow {
                geocode: "500230001001000".into(),
                values: vec![7],
            }],
            create_dates: vec![],
        };
        let elsewhere = JobsByBlock::from_tables(&[(&lodes, "Vermont 2099".into())]).unwrap();
        let e = build_zone_system(&region(), &bgs, &blocks, Some(&elsewhere))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no LODES workplace row"), "{e}");
        assert!(
            e.contains("40"),
            "the message gives the 2020 population: {e}"
        );
        // Without LODES the zones still build, and a region with jobs is fine.
        assert!(build_zone_system(&region(), &bgs, &blocks, None).is_ok());
        assert!(build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).is_ok());
    }

    /// The "empty zone" notice lists only zones with nothing in them, and
    /// does not promise what the model will do.
    #[test]
    fn empty_zone_notice_leaves_out_zones_that_receive_jobs() {
        let (bgs, blocks, jobs) = fixture();
        let find = |zs: &ZoneSystem| {
            zs.notices
                .iter()
                .find(|n| n.id == "zones-empty-kept")
                .map(|n| n.message.clone())
        };
        // With LODES, zone 4 takes the 3 jobs of the water-only block group,
        // so no zone is empty.
        let with_jobs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        assert_eq!(with_jobs.zone_of_block("500070001000000"), Some(4));
        assert_eq!(find(&with_jobs), None);
        // Without LODES, zones 2 (jobs only) and 4 hold nothing.
        let without = build_zone_system(&region(), &bgs, &blocks, None).unwrap();
        let m = find(&without).expect("two empty zones");
        assert!(m.starts_with("2 zones"), "{m}");
        assert!(
            m.contains("500070001002") && m.contains("500070001004"),
            "{m}"
        );
        assert!(!m.contains("no trips"), "{m}");
    }

    #[test]
    fn urban_share_is_population_then_housing_units_then_land() {
        let (bgs, mut blocks, jobs) = fixture();
        // Block group 1001: 30 residents in an urban block, 10 in a rural one.
        blocks.blocks[2].urban_rural = "R".into();
        // Block group 1003 (no residents): 4 units in a rural block, and an
        // urban block with none.
        blocks.blocks[5].urban_rural = "R".into();
        // Block group 1004 (no residents, no units): 250,000 m2 urban,
        // 750,000 m2 with no class.
        blocks.blocks[8].urban_rural = String::new();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        let share = |i: usize| {
            (
                zs.zones[i].urban_population_share(),
                zs.zones[i].urban_share_basis(),
            )
        };
        assert_eq!(share(0), (0.75, UrbanShareBasis::Population));
        // Jobs do not enter: block group 1002 has jobs only, on urban land.
        assert_eq!(share(1), (1.0, UrbanShareBasis::LandArea));
        assert_eq!(share(2), (0.0, UrbanShareBasis::HousingUnits));
        assert_eq!(share(3), (0.25, UrbanShareBasis::LandArea));
        let n = zs
            .notices
            .iter()
            .find(|n| n.id == "zones-urban-share")
            .unwrap();
        // 30 of the region's 40 residents are in urban blocks.
        assert!(n.message.contains("75.0 percent"), "{}", n.message);
        assert!(
            n.message.contains(
                "1 zones are 90 percent urban or more, 1 are under 10 percent, and 2 are in between"
            ),
            "{}",
            n.message
        );
        // A zone with no blocks at all is 0.
        let z = Zone {
            blocks: vec![],
            ..zs.zones[0].clone()
        };
        assert_eq!(
            (z.urban_population_share(), z.urban_share_basis()),
            (0.0, UrbanShareBasis::None)
        );
        // A zone system saved before the field existed still loads.
        let old = serde_json::to_string(&zs.zones[0].blocks[0])
            .unwrap()
            .replace(",\"urban\":true", "");
        assert!(!old.contains("urban"));
        let b: ZoneBlock = serde_json::from_str(&old).unwrap();
        assert!(!b.urban);
    }

    #[test]
    fn locate_and_crosswalk() {
        let (bgs, blocks, jobs) = fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        assert_eq!(zs.locate(ll(-72.985, 44.005)), Some(2));
        assert_eq!(zs.locate(ll(-72.5, 44.005)), None);
        assert_eq!(zs.nearest_zone(ll(-72.5, 44.005)), Some(4));
        let cw = zs.crosswalk_csv();
        let lines: Vec<&str> = cw.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(
            lines[0].ends_with(",urban_population_share,urban_share_basis"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with("1,500070001001,50007000100,50007,247.1054,"),
            "{}",
            lines[1]
        );
        // The fixture's blocks are all urban: zone 1 by population, zone 3
        // (seasonal homes only) by housing units, zone 4 by land area.
        assert!(
            lines[1].ends_with(",false,1.0000,population"),
            "{}",
            lines[1]
        );
        assert!(
            lines[3].ends_with(",housing_units,false,1.0000,housing_units"),
            "{}",
            lines[3]
        );
        assert!(lines[4].ends_with(",1.0000,land_area"), "{}", lines[4]);
    }

    #[test]
    fn refuses_other_layers_and_empty_regions() {
        let (mut bgs, blocks, _) = fixture();
        bgs.layer = TigerLayer::Tract;
        assert!(build_zone_system(&region(), &bgs, &blocks, None).is_err());
        let other = Region::new("Elsewhere", [CountyFips::new("50", "001").unwrap()]).unwrap();
        let (bgs, _, _) = fixture();
        assert!(build_zone_system(&other, &bgs, &blocks, None).is_err());
    }
}

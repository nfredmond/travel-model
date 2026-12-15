//! Default speeds, lanes, capacities, and volume-delay parameters, each from
//! a published table. In Chittenden County, Vermont, only 4.7 percent of
//! OpenStreetMap ways carry a speed limit and 5.5 percent a lane count, so
//! these values decide most link attributes.
//!
//! Sources (see [`crate::sources`] for full citations), all checked on
//! 2026-11-15:
//!
//! - **FHWA** = FHWA, *Sample Methodologies for Regional Emissions Analysis
//!   in Small Urban and Rural Areas*, Appendix (page updated 2017-06-28),
//!   whose tables cite NCHRP Report 387 (1997). The builder uses its
//!   free-flow speed equations from posted speed, its signal delay defaults,
//!   and its per-lane capacities ("Example - Computation of Default
//!   Capacities by Functional Class and Area/Terrain Type", column
//!   "Cap/Lane"). The page labels its tables examples. Its free-flow speed
//!   table and its "updated BPR" parameters are kept here for reference and
//!   are no longer used (see [`crate::speeds`] and [`bpr_parameters`]).
//! - **MTC** = Metropolitan Transportation Commission, Travel Model One
//!   (the donor model): `SpeedCapacity_1hour.block` for ramp speed and
//!   capacity, the fallback speeds, and the local-street capacity check, and
//!   `SpeedFlowCurve.block` for the freeway volume-delay curve.
//! - **OSRM** = OSRM v26.11.0 `profiles/car.lua` (BSD 2-Clause, Copyright
//!   (c) 2017, Project OSRM contributors): the default speed for tracks open
//!   to motor vehicles. Its `speeds.highway` values for `*_link` ways are
//!   kept for reference and are no longer used.
//! - **OSM wiki** = `Key:lanes`, section "Assumptions", revision 2971941.

use serde::{Deserialize, Serialize};

use crate::sources::SourceId;

/// Meters per international mile.
pub const METERS_PER_MILE: f64 = 1609.344;
/// Kilometers per hour in one mile per hour.
pub const KMH_PER_MPH: f64 = 1.609344;

/// Area type, as in the FHWA tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AreaType {
    /// Central business district.
    Cbd,
    Urban,
    Suburban,
    Rural,
}

impl AreaType {
    pub const ALL: [AreaType; 4] = [
        AreaType::Cbd,
        AreaType::Urban,
        AreaType::Suburban,
        AreaType::Rural,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AreaType::Cbd => "CBD",
            AreaType::Urban => "urban",
            AreaType::Suburban => "suburban",
            AreaType::Rural => "rural",
        }
    }

    /// Reads an area type code: `cbd`, `urban`, `suburban`, or `rural` (any
    /// case), or the numbers 1 to 4 in that order.
    pub fn from_code(code: &str) -> Option<AreaType> {
        match code.trim().to_ascii_lowercase().as_str() {
            "cbd" | "1" => Some(AreaType::Cbd),
            "urban" | "2" => Some(AreaType::Urban),
            "suburban" | "3" => Some(AreaType::Suburban),
            "rural" | "4" => Some(AreaType::Rural),
            _ => None,
        }
    }
}

/// Terrain, as in the FHWA capacity table. It changes rural capacities only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Terrain {
    Level,
    Rolling,
    Mountainous,
}

impl Terrain {
    pub fn label(self) -> &'static str {
        match self {
            Terrain::Level => "level",
            Terrain::Rolling => "rolling",
            Terrain::Mountainous => "mountainous",
        }
    }
}

/// Facility class of a car link. The first five are the columns of the FHWA
/// free-flow speed table; ramps and zone connectors are added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FacilityClass {
    Freeway,
    Expressway,
    /// `highway=motorway_link` and `highway=trunk_link`.
    Ramp,
    Arterial,
    Collector,
    Local,
    /// A zone connector, not a road.
    Connector,
}

impl FacilityClass {
    pub const ROADS: [FacilityClass; 6] = [
        FacilityClass::Freeway,
        FacilityClass::Expressway,
        FacilityClass::Ramp,
        FacilityClass::Arterial,
        FacilityClass::Collector,
        FacilityClass::Local,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FacilityClass::Freeway => "freeway",
            FacilityClass::Expressway => "expressway",
            FacilityClass::Ramp => "ramp",
            FacilityClass::Arterial => "arterial",
            FacilityClass::Collector => "collector",
            FacilityClass::Local => "local",
            FacilityClass::Connector => "connector",
        }
    }

    /// The facility class for an OpenStreetMap `highway` value, or `None`
    /// when the car network does not use it. `expressway` is the way's
    /// `expressway=yes` tag.
    ///
    /// The mapping is this project's judgment. OpenStreetMap ranks roads by
    /// their importance to the network, not by functional class, and the
    /// wiki's 2021 US highway classification guidance (revision 3078374)
    /// warns against matching its values one for one with state functional
    /// classes. The guidance supports two points only: `trunk` marks the
    /// most important non-motorway routes, including ordinary two-lane rural
    /// highways (its example photo is US 7 in Charlotte, Vermont), and
    /// expressways carry `expressway=yes`. So a trunk way is an arterial
    /// unless it carries `expressway=yes`. The rest is judgment: `motorway`
    /// is a freeway, `primary` and `secondary` arterials, `tertiary` a
    /// collector, and `unclassified`, `residential`, and `living_street`
    /// local streets. Turn slips (`primary_link` and the like) take the class
    /// of their road; freeway and trunk ramps form their own class.
    pub fn from_highway(highway: &str, expressway: bool) -> Option<FacilityClass> {
        Some(match highway {
            "motorway" => FacilityClass::Freeway,
            "motorway_link" | "trunk_link" => FacilityClass::Ramp,
            "trunk" if expressway => FacilityClass::Expressway,
            "trunk" | "primary" | "primary_link" | "secondary" | "secondary_link" => {
                FacilityClass::Arterial
            }
            "tertiary" | "tertiary_link" => FacilityClass::Collector,
            "unclassified" | "residential" | "living_street" => FacilityClass::Local,
            _ => return None,
        })
    }

    /// The class of a way the car network admits: as [`Self::from_highway`],
    /// and a track open to motor vehicles (see
    /// [`crate::tags::car_passable`]) is a local road.
    pub fn for_car_way(highway: &str, expressway: bool) -> Option<FacilityClass> {
        if highway == "track" {
            Some(FacilityClass::Local)
        } else {
            Self::from_highway(highway, expressway)
        }
    }
}

/// FHWA free-flow speed look-up table, miles per hour, by facility class
/// (freeway, expressway, arterial, collector, local) and area type (CBD,
/// urban, suburban, rural). FHWA, "Example - Look-up table of default
/// free-flow speeds (mph)", source NCHRP Report 387 (1997). FHWA presents it
/// as an example of a table an agency would build from the equations.
///
/// The builder no longer uses it: in the hold-out test
/// (`tests/holdout_speeds.rs`) it missed the free-flow speed of tagged links
/// by 8.5 mph in Chittenden County and 10.3 mph in Nevada County,
/// California, on average. It stays as the rule that test compares against.
pub const FHWA_FREE_FLOW_MPH: [[f64; 4]; 5] = [
    // CBD, urban, suburban, rural
    [50.0, 55.0, 60.0, 65.0], // freeway
    [45.0, 50.0, 55.0, 60.0], // expressway
    [40.0, 45.0, 50.0, 55.0], // arterial
    [35.0, 40.0, 45.0, 50.0], // collector
    [30.0, 35.0, 40.0, 45.0], // local
];

fn area_col(a: AreaType) -> usize {
    match a {
        AreaType::Cbd => 0,
        AreaType::Urban => 1,
        AreaType::Suburban => 2,
        AreaType::Rural => 3,
    }
}

/// Free-flow speed from the FHWA example table, for every class but ramps
/// and connectors. Reference only; see [`FHWA_FREE_FLOW_MPH`].
pub fn table_free_flow_mph(class: FacilityClass, area: AreaType) -> Option<f64> {
    let row = match class {
        FacilityClass::Freeway => 0,
        FacilityClass::Expressway => 1,
        FacilityClass::Arterial => 2,
        FacilityClass::Collector => 3,
        FacilityClass::Local => 4,
        FacilityClass::Ramp | FacilityClass::Connector => return None,
    };
    Some(FHWA_FREE_FLOW_MPH[row][area_col(area)])
}

/// Speeds in km/h for `highway=*_link` ways, from OSRM v26.11.0
/// `profiles/car.lua`, `speeds.highway` (BSD 2-Clause, Copyright (c) 2017,
/// Project OSRM contributors). OSRM uses them as routing speeds. Reference
/// only: the builder now gives a ramp MTC's ramp speed and a turn slip its
/// road's typical speed (see [`crate::speeds`]).
pub const OSRM_LINK_SPEED_KMH: [(&str, f64); 5] = [
    ("motorway_link", 45.0),
    ("trunk_link", 40.0),
    ("primary_link", 30.0),
    ("secondary_link", 25.0),
    ("tertiary_link", 20.0),
];

/// OSRM's speed for a highway value outside its speed table that an access
/// tag opens to cars, km/h (`profiles/car.lua:36`, `default_speed = 10`;
/// BSD 2-Clause, Copyright (c) 2017, Project OSRM contributors). Used for
/// tracks tagged open to motor vehicles that carry no posted speed.
pub const OSRM_DEFAULT_SPEED_KMH: f64 = 10.0;

/// [`OSRM_DEFAULT_SPEED_KMH`] in miles per hour.
pub fn osrm_default_speed_mph() -> f64 {
    OSRM_DEFAULT_SPEED_KMH / KMH_PER_MPH
}

/// OSRM's speed for a `*_link` highway value, in miles per hour.
pub fn osrm_link_speed_mph(highway: &str) -> Option<f64> {
    OSRM_LINK_SPEED_KMH
        .iter()
        .find(|(h, _)| *h == highway)
        .map(|(_, kmh)| kmh / KMH_PER_MPH)
}

/// MTC Travel Model One free-flow speeds, miles per hour, by area type (rows:
/// 0 regional core, 1 CBD, 2 urban business, 3 urban, 4 suburban, 5 rural)
/// and facility type (columns: 1 freeway-to-freeway connector, 2 freeway,
/// 3 expressway, 4 collector, 5 freeway ramp, 6 dummy link, 7 major arterial,
/// 8 managed freeway, 9 special facility, 10 toll plaza).
///
/// Source: Metropolitan Transportation Commission, `travel-model-one`,
/// `model-files/scripts/block/SpeedCapacity_1hour.block`, `SPDCAP SPEED`
/// rows 01 to 51 (lines 9 to 14), at commit
/// 69217ac37f4d59f2a70a699da2c1800daac249f6 (file last changed in commit
/// 4da56a66, 2020-02-17), read 2026-11-15. The facility and area type codes
/// are from MTC's "Master Network Look-up Tables" page. The table has no
/// class for local streets: collector is its lowest class.
pub const MTC_SPEED_MPH: [[f64; 10]; 6] = [
    [40.0, 55.0, 40.0, 10.0, 30.0, 18.0, 20.0, 55.0, 55.0, 40.0],
    [40.0, 55.0, 40.0, 15.0, 30.0, 18.0, 25.0, 55.0, 60.0, 45.0],
    [45.0, 60.0, 45.0, 20.0, 35.0, 18.0, 30.0, 60.0, 65.0, 55.0],
    [45.0, 60.0, 45.0, 25.0, 35.0, 18.0, 30.0, 60.0, 50.0, 25.0],
    [50.0, 65.0, 50.0, 30.0, 40.0, 18.0, 35.0, 65.0, 45.0, 30.0],
    [50.0, 65.0, 55.0, 35.0, 40.0, 18.0, 40.0, 65.0, 50.0, 40.0],
];

/// MTC Travel Model One capacities, vehicles per lane per hour, by area type
/// and facility type, laid out as [`MTC_SPEED_MPH`]. Source: the same file,
/// `SPDCAP CAPACITY` rows 01 to 51 (lines 1 to 6).
pub const MTC_CAPACITY_VPHPL: [[f64; 10]; 6] = [
    [
        1850.0, 2050.0, 1450.0, 600.0, 1450.0, 0.0, 900.0, 2150.0, 2100.0, 1500.0,
    ],
    [
        1850.0, 2050.0, 1450.0, 650.0, 1500.0, 0.0, 950.0, 2150.0, 2150.0, 1650.0,
    ],
    [
        1950.0, 2100.0, 1600.0, 700.0, 1550.0, 0.0, 1000.0, 2200.0, 2200.0, 1700.0,
    ],
    [
        1950.0, 2100.0, 1600.0, 700.0, 1550.0, 0.0, 1000.0, 2200.0, 1950.0, 1000.0,
    ],
    [
        2000.0, 2150.0, 1650.0, 900.0, 1550.0, 0.0, 1050.0, 2250.0, 2000.0, 1050.0,
    ],
    [
        2000.0, 2150.0, 1650.0, 950.0, 1550.0, 0.0, 1050.0, 2250.0, 2050.0, 1100.0,
    ],
];

/// The MTC area type row this builder reads for an FHWA area type: CBD is
/// MTC's CBD (1), urban is MTC's urban (3), suburban (4), rural (5). MTC's
/// regional core (0) and urban business (2) rows are not used. This pairing
/// is this builder's judgment; the two agencies define area types
/// differently.
pub fn mtc_area_row(a: AreaType) -> usize {
    match a {
        AreaType::Cbd => 1,
        AreaType::Urban => 3,
        AreaType::Suburban => 4,
        AreaType::Rural => 5,
    }
}

/// The MTC facility type (1 to 10) this builder reads for a facility class.
/// A local street reads the collector column, MTC's lowest class.
pub fn mtc_facility_type(class: FacilityClass) -> Option<usize> {
    Some(match class {
        FacilityClass::Freeway => 2,
        FacilityClass::Expressway => 3,
        FacilityClass::Ramp => 5,
        FacilityClass::Arterial => 7,
        FacilityClass::Collector | FacilityClass::Local => 4,
        FacilityClass::Connector => return None,
    })
}

/// MTC's free-flow speed for a facility class and area type, mph.
pub fn mtc_free_flow_mph(class: FacilityClass, area: AreaType) -> Option<f64> {
    mtc_facility_type(class).map(|ft| MTC_SPEED_MPH[mtc_area_row(area)][ft - 1])
}

/// MTC's capacity for a facility class and area type, vehicles per lane per hour.
pub fn mtc_capacity_per_lane(class: FacilityClass, area: AreaType) -> Option<f64> {
    mtc_facility_type(class).map(|ft| MTC_CAPACITY_VPHPL[mtc_area_row(area)][ft - 1])
}

/// Smallest sample from which a typical posted speed is taken for a group of
/// links (a facility class, or a class in rural or non-rural zones): this
/// many miles of links that carry a posted speed, and
/// [`TYPICAL_SPEED_MIN_WAYS`] OpenStreetMap ways. Both are this builder's
/// judgment, chosen so that one mapper's tags on one road cannot set a
/// county's default.
pub const TYPICAL_SPEED_MIN_MILES: f64 = 5.0;
/// See [`TYPICAL_SPEED_MIN_MILES`].
pub const TYPICAL_SPEED_MIN_WAYS: usize = 10;

/// Posted speed above which FHWA's high-speed free-flow equation applies, mph.
pub const HIGH_SPEED_POSTED_MPH: f64 = 50.0;

/// Free-flow speed from a posted speed on an unsignalized link (FHWA,
/// "Free-flow speed equation for unsignalized facilities", from NCHRP 387):
/// `0.88 * Sp + 14` when the posted speed is above 50 mph, `0.79 * Sp + 12`
/// otherwise.
pub fn free_flow_from_posted_mph(posted_mph: f64) -> f64 {
    if posted_mph > HIGH_SPEED_POSTED_MPH {
        0.88 * posted_mph + 14.0
    } else {
        0.79 * posted_mph + 12.0
    }
}

/// Mid-block free-flow speed on a signalized link (FHWA, "Free-flow speed
/// equation for signalized facilities"): `0.79 * Sp + 12`.
pub fn midblock_free_flow_mph(posted_mph: f64) -> f64 {
    0.79 * posted_mph + 12.0
}

/// Default cycle length, seconds (FHWA: "C = 120 seconds").
pub const SIGNAL_CYCLE_S: f64 = 120.0;
/// Default effective green ratio (FHWA: "g/C = 0.45").
pub const SIGNAL_G_OVER_C: f64 = 0.45;
/// Delay factor for uncoordinated traffic-actuated signals (FHWA: "DF = 0.9
/// for uncoordinated traffic actuated signals"). OpenStreetMap does not
/// record coordination, so every signal is treated this way.
pub const SIGNAL_DELAY_FACTOR: f64 = 0.9;

/// Traffic signal nodes this close to one another, in meters, directly or
/// through other signal nodes, are one intersection: a trip pays the signal
/// delay once for the group. OpenStreetMap often maps one signalized
/// intersection as several nodes, one per carriageway crossing or stop line.
/// The distance is this builder's judgment: it spans the nodes of a wide
/// divided intersection and is shorter than a city block.
pub const SIGNAL_CLUSTER_M: f64 = 40.0;

/// Delay per signal in seconds: `D = DF * 0.5 * C * (1 - g/C)^2` (FHWA),
/// 16.335 seconds with the defaults above.
pub fn signal_delay_s() -> f64 {
    let r = 1.0 - SIGNAL_G_OVER_C;
    SIGNAL_DELAY_FACTOR * 0.5 * SIGNAL_CYCLE_S * r * r
}

/// Which FHWA capacity row a link uses.
///
/// What the rows mean in the source. In rural areas "Divided Arterial" is
/// the multilane highway equation (more than two lanes) and "Undivided
/// Arterial" the two-lane highway equation. In suburban, urban, and CBD
/// areas both are the signalized arterial equation, and they differ only in
/// the left-turn bay factor (1.10 for divided, 1.00 for undivided); urban and
/// CBD rows also carry a parking factor. The source does not say how to tell
/// the rows apart on a network. This builder's judgment: outside rural
/// areas a one-way way (one carriageway of a divided road, or a one-way
/// street) reads the divided row and a two-way way the undivided row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CapacityRow {
    Freeway,
    /// "Divided Arterial": the multilane highway equation in rural areas, the
    /// signalized arterial equation with left-turn bays elsewhere.
    DividedArterial,
    /// "Undivided Arterial": the two-lane highway equation in rural areas,
    /// the signalized arterial equation without left-turn bays elsewhere.
    UndividedArterial,
    /// "Collector", given for urban areas only.
    UrbanCollector,
    /// Not an FHWA row: the value is from MTC's table (ramps).
    MtcTable,
}

/// FHWA default capacity per lane, vehicles per lane per hour ("Example -
/// Computation of Default Capacities by Functional Class and Area/Terrain
/// Type", column "Cap/Lane"). Returns `None` for combinations the table does
/// not give (the caller then states which row it used instead).
pub fn fhwa_capacity_per_lane(row: CapacityRow, area: AreaType, terrain: Terrain) -> Option<f64> {
    use AreaType::*;
    use Terrain::*;
    Some(match (row, area) {
        (CapacityRow::Freeway, Rural) => match terrain {
            Level => 2000.0,
            Rolling => 1900.0,
            Mountainous => 1600.0,
        },
        (CapacityRow::Freeway, Urban) => 2000.0,
        (CapacityRow::DividedArterial, Rural) => match terrain {
            Level => 1800.0,
            Rolling => 1600.0,
            Mountainous => 1400.0,
        },
        (CapacityRow::DividedArterial, Suburban) => 850.0,
        (CapacityRow::DividedArterial, Urban) => 750.0,
        (CapacityRow::DividedArterial, Cbd) => 650.0,
        (CapacityRow::UndividedArterial, Rural) => match terrain {
            Level => 1100.0,
            Rolling => 900.0,
            Mountainous => 500.0,
        },
        (CapacityRow::UndividedArterial, Suburban) => 750.0,
        (CapacityRow::UndividedArterial, Urban) => 700.0,
        (CapacityRow::UndividedArterial, Cbd) => 600.0,
        (CapacityRow::UrbanCollector, Urban) => 550.0,
        _ => return None,
    })
}

/// How a link's capacity per lane was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CapacityBasis {
    /// The FHWA row and area type apply as published.
    Fhwa,
    /// FHWA freeway row "Urban, all terrain" used for a suburban or CBD
    /// freeway: the table gives freeways for rural and urban areas only.
    FhwaFreewayUrbanRowOutsideRural,
    /// The FHWA rural two-lane or multilane highway equation applied to a
    /// rural collector or local road: the equations depend on lanes and
    /// terrain, not on functional class.
    FhwaRuralHighwayRowForMinorRoad,
    /// The FHWA urban collector value applied to a suburban or CBD collector:
    /// the table gives collectors for urban areas only.
    FhwaUrbanCollectorOutsideUrban,
    /// No longer produced (kept so older saved networks still load): the
    /// FHWA urban collector value on a non-rural local street, unverified.
    UnverifiedLocalStreet,
    /// No longer produced (kept so older saved networks still load): the
    /// FHWA freeway value on a ramp, unverified.
    UnverifiedRamp,
    /// MTC's freeway ramp capacity for the area type
    /// ([`mtc_capacity_per_lane`]).
    MtcRamp,
    /// A non-rural local street: MTC's value for its lowest class, collector,
    /// held to the capacity this network gives a collector (FHWA's urban
    /// collector value), so a local street never carries more than a
    /// collector. See [`local_street_capacity_per_lane`].
    MtcCollectorHeldToCollector,
}

impl CapacityBasis {
    pub fn needs_verification(self) -> bool {
        matches!(
            self,
            CapacityBasis::UnverifiedLocalStreet | CapacityBasis::UnverifiedRamp
        )
    }
}

/// Capacity per lane of a non-rural local street, vehicles per hour. Neither
/// source has a local-street class. MTC's lowest class is collector (650
/// per lane in a CBD, 700 urban, 900 suburban); this network's collectors
/// use FHWA's urban collector value (550). The lower of the two is used, so
/// a local street never carries more than a collector in the same area.
/// With today's tables that is 550 everywhere.
pub fn local_street_capacity_per_lane(area: AreaType) -> f64 {
    let collector =
        fhwa_capacity_per_lane(CapacityRow::UrbanCollector, AreaType::Urban, Terrain::Level)
            .expect("the urban collector row is in the table");
    let mtc = mtc_capacity_per_lane(FacilityClass::Local, area)
        .expect("local streets read the MTC collector column");
    mtc.min(collector)
}

/// Capacity per lane for a car link, with how it was chosen. `lanes_per_dir`
/// is the link's lanes in the direction of travel; `oneway` is true for a
/// one-way way (one carriageway of a divided road, or a one-way street).
pub fn capacity_per_lane(
    class: FacilityClass,
    area: AreaType,
    terrain: Terrain,
    lanes_per_dir: f64,
    oneway: bool,
) -> (f64, CapacityRow, CapacityBasis) {
    let rural = area == AreaType::Rural;
    // Rural highways use the two-lane or the multilane equation by lanes per
    // direction; elsewhere, a one-way way is the divided-arterial row.
    let arterial_row = if rural {
        if lanes_per_dir >= 2.0 {
            CapacityRow::DividedArterial
        } else {
            CapacityRow::UndividedArterial
        }
    } else if oneway {
        CapacityRow::DividedArterial
    } else {
        CapacityRow::UndividedArterial
    };
    let get = |row: CapacityRow, a: AreaType| {
        fhwa_capacity_per_lane(row, a, terrain).expect("row and area type are in the table")
    };
    match class {
        FacilityClass::Freeway => {
            if matches!(area, AreaType::Rural | AreaType::Urban) {
                (
                    get(CapacityRow::Freeway, area),
                    CapacityRow::Freeway,
                    CapacityBasis::Fhwa,
                )
            } else {
                (
                    get(CapacityRow::Freeway, AreaType::Urban),
                    CapacityRow::Freeway,
                    CapacityBasis::FhwaFreewayUrbanRowOutsideRural,
                )
            }
        }
        FacilityClass::Ramp => (
            mtc_capacity_per_lane(FacilityClass::Ramp, area).expect("ramps are in the MTC table"),
            CapacityRow::MtcTable,
            CapacityBasis::MtcRamp,
        ),
        FacilityClass::Expressway | FacilityClass::Arterial => {
            (get(arterial_row, area), arterial_row, CapacityBasis::Fhwa)
        }
        FacilityClass::Collector => {
            if rural {
                (
                    get(arterial_row, area),
                    arterial_row,
                    CapacityBasis::FhwaRuralHighwayRowForMinorRoad,
                )
            } else if area == AreaType::Urban {
                (
                    get(CapacityRow::UrbanCollector, area),
                    CapacityRow::UrbanCollector,
                    CapacityBasis::Fhwa,
                )
            } else {
                (
                    get(CapacityRow::UrbanCollector, AreaType::Urban),
                    CapacityRow::UrbanCollector,
                    CapacityBasis::FhwaUrbanCollectorOutsideUrban,
                )
            }
        }
        FacilityClass::Local => {
            if rural {
                (
                    get(arterial_row, area),
                    arterial_row,
                    CapacityBasis::FhwaRuralHighwayRowForMinorRoad,
                )
            } else {
                (
                    local_street_capacity_per_lane(area),
                    CapacityRow::UrbanCollector,
                    CapacityBasis::MtcCollectorHeldToCollector,
                )
            }
        }
        FacilityClass::Connector => (CONNECTOR_CAPACITY_VPH, arterial_row, CapacityBasis::Fhwa),
    }
}

/// BPR exponent of FHWA's "updated BPR formula" (NCHRP 387): `b = 10`.
/// Reference only. FHWA gives the curve for estimating speeds from known
/// volumes in emissions work, where volume rarely passes capacity. In an
/// assignment it multiplies free-flow time by 52 to 206 at twice capacity,
/// so the builder no longer uses it (see [`bpr_parameters`]).
pub const BPR_BETA: f64 = 10.0;
/// Alpha of FHWA's updated BPR formula for facilities with signals spaced two
/// miles apart or less (`a = 0.05`). Reference only; see [`BPR_BETA`].
pub const BPR_ALPHA_SIGNALIZED: f64 = 0.05;
/// Alpha of FHWA's updated BPR formula for all other facilities
/// (`a = 0.20`). Reference only; see [`BPR_BETA`].
pub const BPR_ALPHA_OTHER: f64 = 0.20;

/// The standard BPR curve, `t = t0 * (1 + 0.15 * (v/c)^4)`. FHWA's page gives
/// it as "the original BPR formula uses a = 0.15 and b = 4". The curve was
/// defined for practical capacity (about level of service C); this network's
/// capacities are FHWA's and MTC's hourly capacities, which are higher, so
/// the curve gives less delay near capacity than its original definition.
pub const BPR_STANDARD_ALPHA: f64 = 0.15;
/// See [`BPR_STANDARD_ALPHA`].
pub const BPR_STANDARD_BETA: f64 = 4.0;

/// MTC Travel Model One's freeway curve, "BPR Variation for Freeway Links":
/// `TC = T0 * (1 + 0.20 * ((V/C)/0.75)^6)` (`travel-model-one`,
/// `model-files/scripts/block/SpeedFlowCurve.block`, lines 2 to 6, at commit
/// 69217ac37f4d59f2a70a699da2c1800daac249f6; file last changed in commit
/// 344ca14d, 2019-10-17; read 2026-11-15).
pub const MTC_FREEWAY_ALPHA: f64 = 0.20;
/// The share of capacity at which MTC's freeway curve adds 20 percent.
pub const MTC_FREEWAY_CAPACITY_SHARE: f64 = 0.75;
/// Exponent of MTC's freeway curve.
pub const MTC_FREEWAY_BETA: f64 = 6.0;

/// MTC's freeway curve written on the link's full capacity:
/// `0.20 * ((v/c)/0.75)^6 = (0.20 / 0.75^6) * (v/c)^6`, alpha about 1.1237.
/// The product of six factors of 0.75 is exact in binary, so the value is
/// the same on every machine.
pub fn mtc_freeway_alpha() -> f64 {
    let s = MTC_FREEWAY_CAPACITY_SHARE;
    MTC_FREEWAY_ALPHA / (s * s * s * s * s * s)
}

/// BPR alpha and beta for a facility class. The plan borrows the donor model
/// whole where it can:
///
/// - **Freeways** use MTC's own freeway curve ([`mtc_freeway_alpha`],
///   exponent 6).
/// - **Every other road** uses the standard BPR curve (0.15, 4). MTC gives
///   expressways, ramps, arterials, and collectors an Akcelik curve
///   (`SpeedFlowCurve.block`, lines 9 to 27), which the assignment kernel
///   ported from AequilibraE cannot evaluate: it has the BPR form only.
/// - **Connectors** have no delay (alpha 0).
///
/// `area` is kept for callers and no longer changes the result.
pub fn bpr_parameters(class: FacilityClass, area: AreaType) -> (f64, f64) {
    let _ = area;
    match class {
        FacilityClass::Connector => (0.0, BPR_STANDARD_BETA),
        FacilityClass::Freeway => (mtc_freeway_alpha(), MTC_FREEWAY_BETA),
        _ => (BPR_STANDARD_ALPHA, BPR_STANDARD_BETA),
    }
}

/// The curve MTC's Travel Model One gives each of its facility types,
/// `SpeedFlowCurve.block` lines 2 to 27 at commit
/// 69217ac37f4d59f2a70a699da2c1800daac249f6 (read 2026-11-16).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MtcCurve {
    /// "BPR Variation for Freeway Links", `TC[1]`, `TC[2]`, `TC[8]`, `TC[9]`
    /// (lines 3 to 6): `T0 * (1 + 0.20 * ((V/C)/0.75)^6)`.
    FreewayBpr,
    /// "Akcelik Curve", `TC[3]`, `TC[4]`, `TC[5]`, `TC[7]`, `TC[10]` (lines
    /// 11 to 27).
    Akcelik,
    /// `TC[6] = T0` (line 21): time-based links, here zone connectors.
    FixedTime,
}

/// The curve of an MTC facility type (1 to 10).
pub fn mtc_curve(facility_type: usize) -> Option<MtcCurve> {
    match facility_type {
        1 | 2 | 8 | 9 => Some(MtcCurve::FreewayBpr),
        3 | 4 | 5 | 7 | 10 => Some(MtcCurve::Akcelik),
        6 => Some(MtcCurve::FixedTime),
        _ => None,
    }
}

/// The MTC curve of a facility class, through [`mtc_facility_type`]:
/// freeways the freeway BPR curve; expressways (MTC type 3), ramps (5),
/// arterials (7), and collectors and local streets (4) the Akcelik curve;
/// zone connectors fixed time, as MTC's dummy links (6).
pub fn mtc_curve_for(class: FacilityClass) -> MtcCurve {
    match mtc_facility_type(class) {
        Some(ft) => mtc_curve(ft).expect("the builder's MTC facility types are 2 to 7"),
        None => MtcCurve::FixedTime,
    }
}

/// MTC's critical speed `CritSpd`, mph, by area type row and facility type,
/// laid out as [`MTC_SPEED_MPH`]: the entry for `CAPCLASS = 10 x area type +
/// facility type`. Source: `travel-model-one`,
/// `model-files/scripts/block/FreeFlowSpeed.block`, lines 5 to 69, at commit
/// 69217ac37f4d59f2a70a699da2c1800daac249f6 (file last changed in commit
/// 4da56a66, 2020-02-17), read 2026-11-16. The file's `CAPCLASS = 62` line
/// (37.962) is outside MTC's six area types and not used.
pub const MTC_CRITICAL_SPEED_MPH: [[f64; 10]; 6] = [
    [
        18.835, 25.898, 11.772, 4.709, 11.772, 47.087, 7.063, 25.898, 25.898, 14.126,
    ],
    [
        18.835, 25.898, 11.772, 4.709, 11.772, 47.087, 9.417, 25.898, 28.252, 16.480,
    ],
    [
        21.189, 28.252, 14.126, 7.063, 14.126, 47.087, 11.772, 28.252, 30.607, 18.835,
    ],
    [
        21.189, 28.252, 14.126, 9.417, 14.126, 47.087, 11.772, 28.252, 23.543, 9.417,
    ],
    [
        23.543, 30.607, 16.480, 11.772, 16.480, 47.087, 14.126, 30.607, 21.189, 11.772,
    ],
    [
        23.543, 30.607, 16.480, 14.126, 16.480, 47.087, 16.480, 30.607, 23.543, 16.480,
    ],
];

/// MTC's `CAPCLASS` for a facility class and area type: 10 x the MTC area
/// type row ([`mtc_area_row`]) + the MTC facility type
/// ([`mtc_facility_type`]); `None` for zone connectors.
pub fn mtc_capclass(class: FacilityClass, area: AreaType) -> Option<usize> {
    mtc_facility_type(class).map(|ft| 10 * mtc_area_row(area) + ft)
}

/// MTC's critical speed for a facility class and area type, mph.
pub fn mtc_critical_speed_mph(class: FacilityClass, area: AreaType) -> Option<f64> {
    mtc_facility_type(class).map(|ft| MTC_CRITICAL_SPEED_MPH[mtc_area_row(area)][ft - 1])
}

/// The Akcelik curve's alpha in this project's units, minutes: MTC's curve
/// is `60 * (D/FFS + 0.25 * (z + sqrt(z^2 + 16 J (V/C) D^2)))` in hours
/// times 60 (`SpeedFlowCurve.block` lines 12 to 27), and AequilibraE's
/// kernel is `t0 + length * alpha * (z + sqrt(z^2 + tau (V/C) / C))`
/// (`akcelik.pyx:55-66`), so with `length` 1, alpha is 60 x 0.25.
pub const MTC_AKCELIK_ALPHA_MIN: f64 = 60.0 * 0.25;

/// MTC's Akcelik delay parameter for one link and direction, before the
/// capacity factor: `J D^2 = (D/CritSpd - D/FFS)^2`, hours squared, with `D`
/// the length in miles and `FFS` the free-flow speed in mph
/// (`FreeFlowSpeed.block` lines 82 to 85: `Tc = DISTANCE / CritSpd`,
/// `To = DISTANCE / LI.FFS`, `lw.Ja10000 = ((Tc-To)^2 / DISTANCE^2) * 10000`,
/// and the curve multiplies by `DISTANCE^2` again).
pub fn mtc_akcelik_delay_h2(length_mi: f64, free_flow_mph: f64, critical_mph: f64) -> f64 {
    let tc = length_mi / critical_mph;
    let to = length_mi / free_flow_mph;
    (tc - to) * (tc - to)
}

/// AequilibraE's Akcelik `tau` for MTC's curve: `16 x C x (D/CritSpd -
/// D/FFS)^2`, with `C` the capacity the assignment divides volume by (the
/// period's capacity). From `tau (V/C) / C = 16 J (V/C) D^2`.
pub fn mtc_akcelik_tau(capacity: f64, delay_h2: f64) -> f64 {
    16.0 * capacity * delay_h2
}

/// Hourly capacity given to zone connectors, so they never congest. With
/// alpha 0 the value does not change travel time; it only has to be positive
/// for the assignment's checks.
pub const CONNECTOR_CAPACITY_VPH: f64 = 99_999.0;

/// Where a default lane count came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LaneDefault {
    /// The OSM wiki's assumed count for this highway value.
    OsmWiki,
    /// The OSM wiki gives no two-way count for motorway and trunk (they
    /// should be mapped as two one-way ways). A two-way trunk is taken as one
    /// lane each way, like the wiki's primary row, because US trunk roads
    /// include ordinary two-lane highways; a two-way motorway as two each way.
    TwoWayTrunkOrMotorway,
    /// Not in the wiki's table (`living_street`, `*_link`): one lane each way.
    NotInWikiTable,
    /// The wiki assumes one lane in total on a two-way unclassified road or
    /// track. This builder gives one lane each way instead: in the United
    /// States an unclassified road is usually an ordinary two-lane minor
    /// road, and the FHWA capacity equations need a lane in each direction.
    OneEachWayWhereWikiAssumesOne,
}

/// Default lanes in one direction of travel when the way has no usable
/// `lanes` tag. The OSM wiki `Key:lanes` "Assumptions" table says: a two-way
/// residential, tertiary, secondary, or primary road has 2 lanes and a
/// one-way one 1; an unclassified road or a track has 1 lane, two-way or
/// one-way; one-way motorway and trunk ways have "2 or more" (taken as 2).
/// A two-way road's lanes are split evenly. Where the wiki assumes a single
/// lane shared by both directions (two-way unclassified roads and tracks),
/// this builder departs from it and gives one lane each way
/// ([`LaneDefault::OneEachWayWhereWikiAssumesOne`]).
pub fn default_lanes_per_direction(highway: &str, oneway: bool) -> (f64, LaneDefault) {
    match (highway, oneway) {
        ("motorway" | "trunk", true) => (2.0, LaneDefault::OsmWiki),
        ("motorway", false) => (2.0, LaneDefault::TwoWayTrunkOrMotorway),
        ("trunk", false) => (1.0, LaneDefault::TwoWayTrunkOrMotorway),
        ("primary" | "secondary" | "tertiary" | "residential", _) => (1.0, LaneDefault::OsmWiki),
        ("unclassified" | "track", true) => (1.0, LaneDefault::OsmWiki),
        ("unclassified" | "track", false) => (1.0, LaneDefault::OneEachWayWhereWikiAssumesOne),
        _ => (1.0, LaneDefault::NotInWikiTable),
    }
}

/// Every source this module draws on.
pub const SOURCES: [SourceId; 4] = [
    SourceId::FhwaSampleMethodologies,
    SourceId::MtcTravelModelOne,
    SourceId::OsrmProfiles,
    SourceId::OsmWikiLanes,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_flow_table_matches_fhwa() {
        // Spot values typed from the FHWA page on 2026-11-15.
        assert_eq!(
            table_free_flow_mph(FacilityClass::Freeway, AreaType::Rural),
            Some(65.0)
        );
        assert_eq!(
            table_free_flow_mph(FacilityClass::Local, AreaType::Cbd),
            Some(30.0)
        );
        assert_eq!(
            table_free_flow_mph(FacilityClass::Collector, AreaType::Suburban),
            Some(45.0)
        );
        assert_eq!(
            table_free_flow_mph(FacilityClass::Expressway, AreaType::Urban),
            Some(50.0)
        );
        assert_eq!(
            table_free_flow_mph(FacilityClass::Ramp, AreaType::Urban),
            None
        );
        // Each row rises 5 mph from CBD to rural, and each column falls 5 mph
        // from freeway to local: the published table has that shape.
        for r in 0..5 {
            for c in 1..4 {
                assert_eq!(FHWA_FREE_FLOW_MPH[r][c] - FHWA_FREE_FLOW_MPH[r][c - 1], 5.0);
            }
        }
        for r in 1..5 {
            assert_eq!(FHWA_FREE_FLOW_MPH[r - 1][0] - FHWA_FREE_FLOW_MPH[r][0], 5.0);
        }
    }

    #[test]
    fn mtc_table_matches_the_published_file() {
        // Spot values typed from SpeedCapacity_1hour.block on 2026-11-15.
        use AreaType::*;
        use FacilityClass::*;
        assert_eq!(mtc_free_flow_mph(Collector, Suburban), Some(30.0));
        assert_eq!(mtc_free_flow_mph(Local, Rural), Some(35.0));
        assert_eq!(mtc_free_flow_mph(Arterial, Cbd), Some(25.0));
        assert_eq!(mtc_free_flow_mph(Freeway, Rural), Some(65.0));
        assert_eq!(mtc_free_flow_mph(Ramp, Urban), Some(35.0));
        assert_eq!(mtc_free_flow_mph(Expressway, Rural), Some(55.0));
        assert_eq!(mtc_capacity_per_lane(Ramp, Cbd), Some(1500.0));
        assert_eq!(mtc_capacity_per_lane(Ramp, Suburban), Some(1550.0));
        assert_eq!(mtc_capacity_per_lane(Collector, Urban), Some(700.0));
        assert_eq!(mtc_capacity_per_lane(Local, Suburban), Some(900.0));
        assert_eq!(mtc_capacity_per_lane(Arterial, Rural), Some(1050.0));
        assert_eq!(mtc_capacity_per_lane(Connector, Rural), None);
        // Row and column sums catch a mistyped cell.
        let sum = |t: &[[f64; 10]; 6]| t.iter().flatten().sum::<f64>();
        assert_eq!(sum(&MTC_SPEED_MPH), 2458.0);
        assert_eq!(sum(&MTC_CAPACITY_VPHPL), 86850.0);
    }

    /// `FreeFlowSpeed.block` lines 5 to 69: spot values, the total of the 60
    /// entries (1,280.764 summed from the file's text), and the curve by type.
    #[test]
    fn mtc_critical_speeds_and_curves_match_the_published_files() {
        use AreaType::*;
        use FacilityClass::*;
        assert_eq!(mtc_capclass(Arterial, Suburban), Some(47));
        assert_eq!(mtc_critical_speed_mph(Arterial, Suburban), Some(14.126));
        assert_eq!(mtc_critical_speed_mph(Collector, Cbd), Some(4.709));
        assert_eq!(mtc_critical_speed_mph(Local, Rural), Some(14.126));
        assert_eq!(mtc_critical_speed_mph(Ramp, Urban), Some(14.126));
        assert_eq!(mtc_critical_speed_mph(Expressway, Rural), Some(16.480));
        assert_eq!(mtc_critical_speed_mph(Freeway, Urban), Some(28.252));
        assert_eq!(mtc_critical_speed_mph(Connector, Urban), None);
        let total: f64 = MTC_CRITICAL_SPEED_MPH.iter().flatten().sum();
        assert!((total - 1280.764).abs() < 1e-9, "{total}");
        let curves: Vec<Option<MtcCurve>> = (1..=10).map(mtc_curve).collect();
        use MtcCurve::*;
        assert_eq!(
            curves,
            [
                Some(FreewayBpr),
                Some(FreewayBpr),
                Some(Akcelik),
                Some(Akcelik),
                Some(Akcelik),
                Some(FixedTime),
                Some(Akcelik),
                Some(FreewayBpr),
                Some(FreewayBpr),
                Some(Akcelik),
            ]
        );
        assert_eq!(mtc_curve_for(Freeway), FreewayBpr);
        assert_eq!(mtc_curve_for(Local), Akcelik);
        assert_eq!(mtc_curve_for(Connector), FixedTime);
        assert_eq!(MTC_AKCELIK_ALPHA_MIN, 15.0);
    }

    #[test]
    fn posted_speed_equations() {
        assert!((free_flow_from_posted_mph(65.0) - 71.2).abs() < 1e-12);
        assert!((free_flow_from_posted_mph(50.0) - 51.5).abs() < 1e-12);
        assert!((free_flow_from_posted_mph(25.0) - 31.75).abs() < 1e-12);
        assert!((midblock_free_flow_mph(35.0) - 39.65).abs() < 1e-12);
    }

    #[test]
    fn signal_delay_is_16_point_3_seconds() {
        assert!((signal_delay_s() - 16.335).abs() < 1e-12);
    }

    #[test]
    fn capacity_rows_match_fhwa() {
        use AreaType::*;
        use Terrain::*;
        let c = |class, area, terrain, lanes, oneway| {
            capacity_per_lane(class, area, terrain, lanes, oneway).0
        };
        assert_eq!(c(FacilityClass::Freeway, Rural, Level, 2.0, true), 2000.0);
        assert_eq!(
            c(FacilityClass::Freeway, Rural, Mountainous, 2.0, true),
            1600.0
        );
        assert_eq!(
            c(FacilityClass::Freeway, Suburban, Level, 2.0, true),
            2000.0
        );
        assert_eq!(c(FacilityClass::Arterial, Rural, Level, 1.0, false), 1100.0);
        assert_eq!(
            c(FacilityClass::Arterial, Rural, Rolling, 1.0, false),
            900.0
        );
        assert_eq!(c(FacilityClass::Arterial, Rural, Level, 2.0, true), 1800.0);
        assert_eq!(
            c(FacilityClass::Arterial, Suburban, Level, 1.0, false),
            750.0
        );
        assert_eq!(
            c(FacilityClass::Arterial, Suburban, Level, 2.0, true),
            850.0
        );
        assert_eq!(c(FacilityClass::Arterial, Cbd, Level, 1.0, false), 600.0);
        assert_eq!(c(FacilityClass::Arterial, Urban, Level, 1.0, true), 750.0);
        assert_eq!(c(FacilityClass::Collector, Urban, Level, 1.0, false), 550.0);
        assert_eq!(
            c(FacilityClass::Collector, Rural, Mountainous, 1.0, false),
            500.0
        );
        // Non-rural local streets: MTC's collector value (900 suburban, 700
        // urban, 650 CBD) held to this network's collector capacity, 550.
        for area in [Suburban, Urban, Cbd] {
            let (v, _, b) = capacity_per_lane(FacilityClass::Local, area, Level, 1.0, false);
            assert_eq!(v, 550.0);
            assert_eq!(b, CapacityBasis::MtcCollectorHeldToCollector);
            assert!(!b.needs_verification());
            let (collector, _, _) =
                capacity_per_lane(FacilityClass::Collector, area, Level, 1.0, false);
            assert!(v <= collector, "a local street never exceeds a collector");
        }
        // Ramps: MTC's freeway ramp capacity by area type.
        for (area, want) in [
            (Cbd, 1500.0),
            (Urban, 1550.0),
            (Suburban, 1550.0),
            (Rural, 1550.0),
        ] {
            let (v, row, b) = capacity_per_lane(FacilityClass::Ramp, area, Mountainous, 1.0, true);
            assert_eq!(v, want);
            assert_eq!((row, b), (CapacityRow::MtcTable, CapacityBasis::MtcRamp));
            assert!(!b.needs_verification());
        }
    }

    #[test]
    fn bpr_by_class() {
        // Freeways: MTC's curve, 0.20 * ((v/c)/0.75)^6.
        let (a, b) = bpr_parameters(FacilityClass::Freeway, AreaType::Urban);
        assert_eq!(b, 6.0);
        assert_eq!(a, 0.20 / (729.0 / 4096.0), "0.75^6 is 729/4096");
        // At three quarters of capacity the curve adds 20 percent.
        let add = a * (0.75f64 * 0.75 * 0.75 * 0.75 * 0.75 * 0.75);
        assert!((add - 0.20).abs() < 1e-15);
        // Every other road: the standard curve, in any area type.
        for class in [
            FacilityClass::Expressway,
            FacilityClass::Ramp,
            FacilityClass::Arterial,
            FacilityClass::Collector,
            FacilityClass::Local,
        ] {
            for area in AreaType::ALL {
                assert_eq!(bpr_parameters(class, area), (0.15, 4.0));
            }
        }
        assert_eq!(
            bpr_parameters(FacilityClass::Connector, AreaType::Rural).0,
            0.0
        );
    }

    #[test]
    fn ramp_speeds_from_osrm() {
        assert!((osrm_link_speed_mph("motorway_link").unwrap() - 45.0 / 1.609344).abs() < 1e-12);
        assert_eq!(osrm_link_speed_mph("residential"), None);
    }

    #[test]
    fn classes_from_highway() {
        assert_eq!(
            FacilityClass::from_highway("trunk", false),
            Some(FacilityClass::Arterial)
        );
        assert_eq!(
            FacilityClass::from_highway("trunk", true),
            Some(FacilityClass::Expressway)
        );
        assert_eq!(
            FacilityClass::from_highway("trunk_link", false),
            Some(FacilityClass::Ramp)
        );
        assert_eq!(FacilityClass::from_highway("service", false), None);
        assert_eq!(FacilityClass::from_highway("footway", false), None);
    }

    #[test]
    fn lane_defaults() {
        assert_eq!(default_lanes_per_direction("motorway", true).0, 2.0);
        assert_eq!(default_lanes_per_direction("residential", false).0, 1.0);
        assert_eq!(default_lanes_per_direction("primary", true).0, 1.0);
        assert_eq!(
            default_lanes_per_direction("trunk", false).1,
            LaneDefault::TwoWayTrunkOrMotorway
        );
        // The wiki assumes one lane in total on a two-way unclassified road;
        // the builder gives one each way and says it departs from the wiki.
        assert_eq!(
            default_lanes_per_direction("unclassified", false),
            (1.0, LaneDefault::OneEachWayWhereWikiAssumesOne)
        );
        assert_eq!(
            default_lanes_per_direction("unclassified", true),
            (1.0, LaneDefault::OsmWiki)
        );
        assert_eq!(
            default_lanes_per_direction("track", false),
            (1.0, LaneDefault::OneEachWayWhereWikiAssumesOne)
        );
    }
}

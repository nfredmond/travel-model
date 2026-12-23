//! Every factor external and truck travel uses, with its source. Nothing
//! here is fitted to traffic counts. Values read from a primary source carry
//! the table and page; values this program chose carry the words "this
//! program's judgment"; values not confirmed in a primary source carry
//! `[VERIFY: ...]`, which the run's notices pass on to the planner.

/// NCHRP Report 716 (Cambridge Systematics and others, Transportation
/// Research Board, 2012), read 2026-11-16 from the copy the Kentucky
/// Transportation Cabinet hosts (transportation.ky.gov, "Travel Demand
/// Forecasting.pdf"), because the TRB server refused the connection.
pub const NCHRP_716: &str =
    "NCHRP Report 716, Travel Demand Forecasting: Parameters and Techniques (TRB, 2012)";

/// FHWA, Quick Response Freight Methods, third edition (FHWA-HOP-19-057,
/// 2019), read 2026-11-16 from ops.fhwa.dot.gov.
pub const QRFM_3: &str =
    "FHWA Quick Response Freight Methods, third edition (FHWA-HOP-19-057, 2019)";

/// FHWA TMIP, Accounting for Commercial Vehicles in Urban Transportation
/// Models, Table 2.15 (page updated 2017-06-28), read 2026-11-16: the 1996
/// QRFM's total commercial vehicle trip rates.
pub const TMIP_COMMERCIAL: &str =
    "FHWA TMIP, Accounting for Commercial Vehicles in Urban Transportation Models, Table 2.15";

/// BLS, The Economics Daily, "In 2024, 87 percent of full-time employed
/// people worked on an average weekday" (2025-07-31), read 2026-11-16.
pub const ATUS_2024: &str =
    "BLS American Time Use Survey 2024 (The Economics Daily, July 31, 2025)";

/// Hallenbeck and others, Vehicle Volume Distributions by Classification
/// (FHWA-PL-97-025, 1997), read 2026-11-16 from the University of
/// Washington TRAC copy.
pub const FHWA_VVD_1997: &str =
    "FHWA, Vehicle Volume Distributions by Classification (FHWA-PL-97-025, 1997)";

// ------------------------------------------------------------- commuting

/// Share of employed people who worked on an average weekday in 2024: 80
/// percent (ATUS). It counts work at home too, so the run also takes out
/// the ACS share of workers who usually work at home.
pub const SHARE_WORKING_ON_A_WEEKDAY: f64 = 0.80;

/// Persons per vehicle on home-based work trips by auto, daily: 1.10
/// (NCHRP 716 Table 4.16, from the 2009 NHTS).
pub const WORK_TRIP_OCCUPANCY: f64 = 1.10;

/// One trip to work and one home again on each day worked: this program's
/// judgment, as in any home-based work production-attraction table.
pub const COMMUTE_TRIPS_PER_DAY: f64 = 2.0;

/// The donor model's in-vehicle time coefficient for work tours,
/// `coef_ivt_work` = -0.0134 per minute
/// (`packs/mtc-tm1/configs/tour_mode_choice_coefficients.csv`, from
/// ActivitySim 1.6.0's `prototype_mtc`, which carries MTC Travel Model
/// One's values).
pub const DONOR_WORK_IVT_PER_MIN: f64 = -0.0134;

/// The product of the donor's nest coefficients above the drive-alone
/// alternatives: root 1.00 x AUTO 0.72 x DRIVEALONE 0.35
/// (`tour_mode_choice.yaml` NESTS and `tour_mode_choice_coefficients.csv`).
/// ActivitySim divides a leaf's utility by this product
/// (`core/simulate.py:1169`, `core/logit.py:996`), so between two leaves of
/// one nest a minute weighs `coef_ivt / 0.252`.
pub const DONOR_DRIVE_ALONE_NEST_PRODUCT: f64 = 1.00 * 0.72 * 0.35;

/// Dispersion of the logit that splits each commuting flow across
/// stations, per minute of one-way route time:
/// `2 x 0.0134 / 0.252` = 0.1063.
///
/// No published source gives a station choice parameter for this use (a
/// search of statewide model reports, NCHRP 716, and route choice studies
/// on 2026-11-16 found none that applies). The value is the donor's own
/// sensitivity to drive time between its two drive-alone routes
/// (DRIVEALONEFREE and DRIVEALONEPAY differ only in path, and sit in one
/// nest), so the commuters crossing the edge weigh time as the resident
/// model's commuters do. The donor's utility counts the time both ways
/// (`odt_skims['SOV_TIME'] + dot_skims['SOV_TIME']`), and a commuter uses
/// the station both ways, hence the 2. Not tuned to counts.
/// `[VERIFY: that the donor's free-versus-toll route sensitivity suits the
/// choice among boundary stations]`.
pub fn station_choice_dispersion_per_min() -> f64 {
    2.0 * -DONOR_WORK_IVT_PER_MIN / DONOR_DRIVE_ALONE_NEST_PRODUCT
}

/// Speed of the leg outside the region, from the station to the other
/// county's internal point in a straight line, by station class, mph. This
/// program's judgment, used only to split commuters among stations.
pub fn outside_speed_mph(class: StationClass) -> f64 {
    match class {
        StationClass::Freeway => 60.0,
        StationClass::PrincipalArterial => 50.0,
        StationClass::MinorArterial => 45.0,
        StationClass::Collector => 35.0,
    }
}

// ------------------------------------------------------------- stations

/// The kind of road at an external station, from the HPMS functional system
/// of the count found there, or from the OpenStreetMap road type.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum StationClass {
    /// Interstates, other freeways and expressways (HPMS 1 and 2).
    Freeway,
    /// Other principal arterials (HPMS 3).
    PrincipalArterial,
    /// Minor arterials (HPMS 4).
    MinorArterial,
    /// Major and minor collectors (HPMS 5 and 6).
    Collector,
}

impl StationClass {
    pub fn label(self) -> &'static str {
        match self {
            StationClass::Freeway => "freeway or expressway",
            StationClass::PrincipalArterial => "principal arterial",
            StationClass::MinorArterial => "minor arterial",
            StationClass::Collector => "collector",
        }
    }

    /// From an HPMS functional system code; `None` for local roads.
    pub fn from_f_system(f: u8) -> Option<StationClass> {
        match f {
            1 | 2 => Some(StationClass::Freeway),
            3 => Some(StationClass::PrincipalArterial),
            4 => Some(StationClass::MinorArterial),
            5 | 6 => Some(StationClass::Collector),
            _ => None,
        }
    }

    /// HPMS functional systems of the class.
    pub fn f_systems(self) -> &'static [u8] {
        match self {
            StationClass::Freeway => &[1, 2],
            StationClass::PrincipalArterial => &[3],
            StationClass::MinorArterial => &[4],
            StationClass::Collector => &[5, 6],
        }
    }
}

/// This model restricts through trips to these station classes. NCHRP 716
/// (Section 4.6.1, p. 50) also recommends considering short, logical paths
/// involving lower-class roads. Such pairs are omitted here.
pub fn carries_through_trips(class: StationClass) -> bool {
    matches!(
        class,
        StationClass::Freeway | StationClass::PrincipalArterial
    )
}

/// Share of a station's daily volume that passes through the region.
/// NCHRP 716 (p. 51) reports that Modlin's (1982) formula, meant for urban
/// areas under 100,000 people, gives about 70 percent on Interstates and 30
/// percent on principal arterials in an area of 50,000 people, and about 50
/// and 10 percent at 100,000. These are illustrative percentages for a
/// formula with additional traffic and truck inputs. Linear interpolation,
/// caps at both ends and applying Interstate shares to other freeways are
/// this program's uncalibrated assumptions. The report cautions against
/// transferring through-trip tables (pp. 50–51).
pub fn through_share(class: StationClass, population: f64) -> f64 {
    let (at_50k, at_100k) = match class {
        StationClass::Freeway => (0.70, 0.50),
        StationClass::PrincipalArterial => (0.30, 0.10),
        _ => return 0.0,
    };
    let t = ((population - 50_000.0) / 50_000.0).clamp(0.0, 1.0);
    at_50k + (at_100k - at_50k) * t
}

/// Modlin's (1982) through-trip distribution equations, which NCHRP Report
/// 365 (Martin and McGuckin, 1998) reprints and NCHRP 716 (p. 51) cites:
/// `Y_ij`, the percentage of the through-trip ends at origin station `i`
/// that go to destination station `j`, by the destination's functional
/// class:
///
/// - Interstate: `Y = -2.70 + 0.21 PTTDES_j + 67.86 RTECON_ij`
/// - Principal arterial: `Y = -7.40 + 0.55 PTTDES_j + 24.68 RTECON_ij +
///   45.62 ADT_j / sum ADT`
/// - Minor arterial: `Y = -0.63 + 86.68 ADT_j / sum ADT + 30.04 RTECON_ij`
///
/// with `PTTDES_j` the percentage of through-trip ends at `j`, `RTECON_ij`
/// route continuity (1 when both stations are on the same numbered route,
/// 0 otherwise), and `ADT_j` the destination's daily traffic. Read
/// 2026-11-17 from two copies that agree: Anderson and Abdullah, "A Small
/// Community Through Trip Rate Methodology", UTCA Report 03312 (University
/// Transportation Center for Alabama, February 2005), Eq. 2-2 to 2-4, p. 6,
/// citing Martin and McGuckin (1998); and NCDOT Transportation Planning
/// Branch, "SYNTH in GISDK" (Soon Chung, model user group slides, undated),
/// which also lists Modlin's major and minor collector equations. Neither
/// TRB copy (TRR 842, pp. 16-21, or NCHRP 365) could be reached: the TRB
/// server reset every connection on 2026-11-17.
///
/// The run uses them only as the seed of the Fratar table (see
/// [`super::through`]); the balancing keeps each station's through volume
/// from [`through_share`]. Freeways and expressways take the Interstate
/// equation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModlinEquation {
    pub constant: f64,
    pub per_through_percent: f64,
    pub route_continuity: f64,
    pub per_adt_share: f64,
}

pub const MODLIN_INTERSTATE: ModlinEquation = ModlinEquation {
    constant: -2.70,
    per_through_percent: 0.21,
    route_continuity: 67.86,
    per_adt_share: 0.0,
};
pub const MODLIN_PRINCIPAL_ARTERIAL: ModlinEquation = ModlinEquation {
    constant: -7.40,
    per_through_percent: 0.55,
    route_continuity: 24.68,
    per_adt_share: 45.62,
};
pub const MODLIN_MINOR_ARTERIAL: ModlinEquation = ModlinEquation {
    constant: -0.63,
    per_through_percent: 0.0,
    route_continuity: 30.04,
    per_adt_share: 86.68,
};

/// Where Modlin's equations were read, for the notices.
pub const MODLIN_SOURCE: &str = "Modlin's 1982 paper in Transportation Research Record 842, pp. 16-21, as NCHRP Report 365 (1998) reprints it, read 2026-11-17 in two copies that agree: Anderson and Abdullah's UTCA Report 03312 (2005), Eq. 2-2 to 2-4, and NCDOT's \"SYNTH in GISDK\" slides";

/// The open questions about Modlin's equations, for the notices.
pub const MODLIN_VERIFY: &str = "[VERIFY: Modlin's coefficients against NCHRP Report 365 or TRR 842 themselves, which could not be downloaded (the TRB server reset the connection on 2026-11-17); whether the sum of ADT in the principal arterial equation runs over every station; and whether the equation is chosen by the destination station's class, as UTCA Report 03312 says, or by the origin's, as TTI Report 0-6583-1 (2010) says.]";

impl ModlinEquation {
    /// `Y_ij` in percent: `through_percent` is the destination's
    /// `PTTDES_j`, `adt_share` its `ADT_j / sum ADT`, and `continuous`
    /// whether the two stations are on the same numbered route.
    pub fn percent(&self, through_percent: f64, adt_share: f64, continuous: bool) -> f64 {
        self.constant
            + self.per_through_percent * through_percent
            + self.per_adt_share * adt_share
            + if continuous {
                self.route_continuity
            } else {
                0.0
            }
    }

    /// The equation for a destination station of `class`; `None` for
    /// collectors, which carry no through trips in this run.
    pub fn for_class(class: StationClass) -> Option<ModlinEquation> {
        match class {
            StationClass::Freeway => Some(MODLIN_INTERSTATE),
            StationClass::PrincipalArterial => Some(MODLIN_PRINCIPAL_ARTERIAL),
            StationClass::MinorArterial => Some(MODLIN_MINOR_ARTERIAL),
            StationClass::Collector => None,
        }
    }
}

/// For ordinary station pairs the heading separation must exceed this
/// angle. This is the model's approximation of an unlikely return toward
/// the same place (NCHRP 716, pp. 50 and 51, Figure 4.5). Each
/// road's direction is that of its link across the county line, from the
/// inside end to the outside end. The angle is this program's judgment.
pub const THROUGH_MIN_ANGLE_DEG: f64 = 60.0;

/// Search distance from a station for an HPMS count on the same road, and
/// for joining crossings of one road into one station, meters. This
/// program's judgment.
pub const COUNT_SEARCH_M: f64 = 1_000.0;
/// Counts on one route within [`COUNT_SEARCH_M`] of a station that differ by
/// this factor or more are reported for a planner to check. This program's
/// judgment.
pub const COUNT_SPREAD: f64 = 1.5;
pub const SAME_ROAD_JOIN_M: f64 = 2_000.0;
/// A road that returns to the counties after at least this many miles outside
/// gets a warning, since it can pass towns that are ways out in their own
/// right. This program's judgment.
pub const LONG_RETURN_MI: f64 = 5.0;
/// Carriageways of a divided road, or unnamed crossings of one class,
/// closer than this are one station, meters. This program's judgment.
pub const CARRIAGEWAY_JOIN_M: f64 = 300.0;
/// The two directions of one road are one station when they leave the region
/// within this distance of each other, meters: the distance roads are mapped
/// past the county line. This program's judgment.
pub const OPPOSITE_JOIN_M: f64 = 5_000.0;

// ------------------------------------------------------------- non-work

/// Home-based nonwork attractions per unit, NCHRP 716 Table 4.4 (all person
/// trips, home-based nonwork, Model 3): 0.7 per household, 0.7 per basic
/// job, 8.4 per retail job, 3.5 per service job. Used only as the relative
/// pull of each zone on non-work trips crossing the boundary.
pub const NONWORK_ATTRACTION: NonworkRates = NonworkRates {
    households: 0.7,
    basic: 0.7,
    retail: 8.4,
    service: 3.5,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NonworkRates {
    pub households: f64,
    pub basic: f64,
    pub retail: f64,
    pub service: f64,
}

/// Gamma friction function `t^b * exp(c * t)` for home-based nonwork trips
/// of NCHRP 716 Table 4.5, "Small MPO 1" (50,000 to 200,000 people): b =
/// -1.017, c = -0.079, with t in minutes (Equation 4-10; the scale a cancels
/// in the gravity model).
pub const NONWORK_GAMMA: (f64, f64) = (-1.017, -0.079);

/// Residents' share of the non-work car trips across the region's edge
/// with one end inside: 0.424, the middle of three TxDOT external station
/// surveys that report both residency and trip purpose (Texas
/// Transportation Institute technical summaries, read 2026-11-17 from
/// ftp.txdot.gov/pub/txdot-info/tpp/survey/):
///
/// - Longview 2004 (April 2005): 52,973 resident and 70,318 visitor
///   non-commercial external-local trips a day (Table 16); home-based
///   non-work plus non-home-based trips are 41.71 + 31.56 percent of
///   residents' trips and 44.84 + 30.26 percent of visitors' (Figure 6), so
///   residents make 42.4 percent of the non-work trips.
/// - Lubbock 2005: 25,717 and 33,650 (Table 13); 32.94 + 35.79 and
///   55.62 + 23.11 percent; 40.0 percent.
/// - Abilene 2005: 46,827 and 20,992 (Table 17, whose columns do not add
///   up row by row); 33.85 + 44.78 and 48.19 + 33.90 percent; 68.1
///   percent.
///
/// Bryan-College Station 2003 (20,451 and 42,752, 32.4 percent of all
/// purposes) gives no purpose by residency. NCHRP 716 (p. 52) says an
/// external survey is the only source for this split and that little
/// transferable information exists. The choice of the middle value is this
/// program's judgment.
pub const NONWORK_RESIDENT_SHARE: f64 = 0.424;

/// Where [`NONWORK_RESIDENT_SHARE`] comes from, for the notices.
pub const NONWORK_RESIDENT_SOURCE: &str = "the middle of three TxDOT external station surveys that report residency and trip purpose, in TTI's technical summaries read 2026-11-17 from ftp.txdot.gov: Longview 2004 gives 42.4 percent, Lubbock 2005 40.0 percent, and Abilene 2005 68.1 percent, from each survey's resident and visitor external-local trips and each group's shares of home-based non-work and non-home-based trips";

/// The open question about [`NONWORK_RESIDENT_SHARE`], for the notices.
pub const NONWORK_RESIDENT_VERIFY: &str = "[VERIFY: the residents' share of non-work trips across this region's edge; it comes from three Texas cities surveyed in 2004 and 2005 and ranges from 40 to 68 percent among them, and NCHRP 716 (p. 52) warns that such splits transfer poorly between areas.]";

/// Times below this are raised to it before the gamma function, minutes, so
/// `t^b` stays finite. This program's judgment.
pub const MIN_GRAVITY_MINUTES: f64 = 1.0;

// ------------------------------------------------------------- trucks

/// Commercial vehicle classes: QRFM's light trucks (two axles, four tires:
/// pickups, vans, and SUVs in commercial use), medium (single unit, six or
/// more tires), and heavy (combination units).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TruckClass {
    Light,
    SingleUnit,
    Combination,
}

impl TruckClass {
    pub const ALL: [TruckClass; 3] = [
        TruckClass::Light,
        TruckClass::SingleUnit,
        TruckClass::Combination,
    ];
    pub fn label(self) -> &'static str {
        match self {
            TruckClass::Light => "light commercial (four tires)",
            TruckClass::SingleUnit => "single-unit truck",
            TruckClass::Combination => "combination truck",
        }
    }
}

/// Daily trip ends (origins, and as many destinations) per unit: [ag,
/// mining, and construction jobs; manufacturing, transportation,
/// communications, utilities, and wholesale jobs; retail jobs; office and
/// service jobs; households].
///
/// Light and single-unit rates are the 1996 QRFM rates as QRFM third
/// edition Table 35 prints them (p. 154 and 155). The same table prints
/// 1.573, 1.284, 1.206, 0.514, and 0.388 in the 1996 QRFM column for heavy
/// trucks; those equal the three classes added together, and FHWA TMIP
/// Table 2.15 gives the same figures as the 1996 QRFM's total commercial
/// vehicle rates. The combination rates here are that total minus the
/// light and single-unit rates. [VERIFY: the combination rates against
/// QRFM 1996 Table 4.1; the 1996 manual could not be downloaded.]
pub fn truck_rates(class: TruckClass) -> [f64; 5] {
    match class {
        TruckClass::Light => [1.110, 0.938, 0.888, 0.437, 0.251],
        TruckClass::SingleUnit => [0.289, 0.242, 0.253, 0.068, 0.099],
        TruckClass::Combination => [0.174, 0.104, 0.065, 0.009, 0.038],
    }
}

/// The 1996 QRFM total commercial vehicle rates (TMIP Table 2.15), which
/// [`truck_rates`] of the three classes add up to.
pub const TRUCK_TOTAL_RATES: [f64; 5] = [1.573, 1.284, 1.206, 0.514, 0.388];

/// Exponential friction `exp(c * t)`, t in minutes, QRFM third edition
/// Table 36 and Figures 35 and 36 (1996 QRFM column): light -0.08,
/// single unit -0.10, combination -0.03.
pub fn truck_friction(class: TruckClass) -> f64 {
    match class {
        TruckClass::Light => -0.08,
        TruckClass::SingleUnit => -0.10,
        TruckClass::Combination => -0.03,
    }
}

/// Passenger car equivalents: QRFM third edition (p. 180) cites the
/// Highway Capacity Manual's 1.5 for trucks of six or more tires on level
/// terrain and 2.0 for combination units; four-tire commercial vehicles
/// need no adjustment.
pub fn truck_pce(class: TruckClass) -> f64 {
    match class {
        TruckClass::Light => 1.0,
        TruckClass::SingleUnit => 1.5,
        TruckClass::Combination => 2.0,
    }
}

// ------------------------------------------------------------- time of day

/// Share of daily trips by the hour the trip starts (index 0 is midnight
/// to 1:00), auto modes, from the 2009 NHTS: NCHRP 716 Table C.11, "Auto
/// Modes" (p. C-23). Percent.
pub mod hourly {
    pub const HBW_FROM_HOME: [f64; 24] = [
        0.1, 0.0, 0.0, 0.1, 1.5, 5.4, 11.7, 14.3, 7.5, 2.7, 1.3, 1.0, 1.5, 1.7, 1.7, 1.1, 1.0, 0.5,
        0.3, 0.2, 0.2, 0.2, 0.3, 0.2,
    ];
    pub const HBW_TO_HOME: [f64; 24] = [
        0.5, 0.2, 0.1, 0.2, 0.0, 0.0, 0.0, 0.1, 0.1, 0.3, 0.3, 1.0, 1.8, 1.4, 2.7, 6.3, 8.9, 10.6,
        4.4, 1.9, 1.2, 1.3, 1.3, 1.3,
    ];
    pub const NONHOME_BASED: [f64; 24] = [
        0.2, 0.1, 0.1, 0.0, 0.4, 0.5, 1.6, 4.9, 5.1, 5.1, 6.5, 9.4, 10.6, 8.7, 8.5, 9.2, 8.4, 7.4,
        5.0, 3.8, 2.2, 1.4, 0.8, 0.3,
    ];
    pub const ALL_TRIPS: [f64; 24] = [
        0.3, 0.1, 0.1, 0.1, 0.4, 1.4, 3.5, 7.7, 5.9, 4.7, 5.1, 6.0, 6.8, 6.1, 6.9, 8.3, 8.4, 8.7,
        6.7, 4.8, 3.5, 2.4, 1.4, 0.8,
    ];
    /// Through trucks: FHWA (1997) describes long-haul through-truck
    /// traffic as a flat distribution over the day; one twenty-fourth an
    /// hour.
    pub const FLAT: [f64; 24] = [1.0; 24];
}

/// Which hourly distribution a flow follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeOfDay {
    /// Toward work: NHTS home-based work, from home.
    ToWork,
    /// Back from work: NHTS home-based work, to home.
    FromWork,
    /// NHTS all trips (non-work external and through cars).
    AllTrips,
    /// Business-day trucks: the NHTS nonhome-based auto distribution stands
    /// in. [VERIFY: no national hourly truck distribution was found in a
    /// primary source; FHWA (1997) describes a single business-day peak,
    /// which this distribution has.]
    BusinessDay,
    /// Through trucks: flat (FHWA 1997).
    Flat,
}

impl TimeOfDay {
    pub fn hourly(self) -> &'static [f64; 24] {
        match self {
            TimeOfDay::ToWork => &hourly::HBW_FROM_HOME,
            TimeOfDay::FromWork => &hourly::HBW_TO_HOME,
            TimeOfDay::AllTrips => &hourly::ALL_TRIPS,
            TimeOfDay::BusinessDay => &hourly::NONHOME_BASED,
            TimeOfDay::Flat => &hourly::FLAT,
        }
    }

    /// Shares of the day's trips in each period, from the clock hours of
    /// each period (`hours` as the pack's trip matrices define them). The
    /// shares add to one when the periods cover every hour once.
    pub fn period_shares(self, hours: &[(String, Vec<u32>)]) -> Vec<f64> {
        let h = self.hourly();
        let total: f64 = h.iter().sum();
        hours
            .iter()
            .map(|(_, hs)| {
                let s: f64 = hs.iter().map(|&x| h[x as usize % 24]).sum();
                s / total
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hourly_tables_add_up_as_printed() {
        // NCHRP 716 Table C.11 prints the totals of each column.
        let sum = |v: &[f64; 24]| (v.iter().sum::<f64>() * 10.0).round() / 10.0;
        // Each of the 24 hours is rounded to 0.1 in the table, so the
        // printed hours add to 54.5 and 45.9 against printed totals of 54.4
        // and 45.6.
        assert!((sum(&hourly::HBW_FROM_HOME) - 54.4).abs() <= 0.1 + 1e-9);
        assert!((sum(&hourly::HBW_TO_HOME) - 45.6).abs() <= 0.3 + 1e-9);
        assert!((sum(&hourly::NONHOME_BASED) - 100.0).abs() <= 0.3 + 1e-9);
        assert!((sum(&hourly::ALL_TRIPS) - 100.0).abs() <= 0.3 + 1e-9);
        // Its 7-9 a.m. and 3-6 p.m. rows.
        let rows = |v: &[f64; 24], hs: &[usize]| {
            (hs.iter().map(|&h| v[h]).sum::<f64>() * 10.0).round() / 10.0
        };
        assert_eq!(rows(&hourly::HBW_FROM_HOME, &[7, 8]), 21.8);
        // Printed 25.7; the printed hours add to 25.8 (rounding in the table).
        assert!((rows(&hourly::HBW_TO_HOME, &[15, 16, 17]) - 25.7).abs() <= 0.1 + 1e-9);
        assert_eq!(rows(&hourly::ALL_TRIPS, &[7, 8]), 13.6);
        assert_eq!(rows(&hourly::NONHOME_BASED, &[15, 16, 17]), 25.0);
    }

    #[test]
    fn combination_rates_are_the_total_less_the_other_two() {
        for k in 0..5 {
            let sum: f64 = TruckClass::ALL.iter().map(|c| truck_rates(*c)[k]).sum();
            assert!(
                (sum - TRUCK_TOTAL_RATES[k]).abs() < 1e-9,
                "column {k}: {sum}"
            );
        }
    }

    #[test]
    fn through_shares_follow_nchrp_716() {
        let f = |c, p| (through_share(c, p) * 1000.0).round() / 1000.0;
        assert_eq!(f(StationClass::Freeway, 50_000.0), 0.70);
        assert_eq!(f(StationClass::Freeway, 100_000.0), 0.50);
        assert_eq!(f(StationClass::Freeway, 75_000.0), 0.60);
        assert_eq!(f(StationClass::Freeway, 168_661.0), 0.50);
        assert_eq!(f(StationClass::PrincipalArterial, 30_000.0), 0.30);
        assert_eq!(f(StationClass::PrincipalArterial, 100_000.0), 0.10);
        assert_eq!(f(StationClass::MinorArterial, 50_000.0), 0.0);
        assert_eq!(f(StationClass::Collector, 50_000.0), 0.0);
    }

    #[test]
    fn period_shares_cover_the_day() {
        let hours: Vec<(String, Vec<u32>)> = vec![
            ("EA".into(), vec![3, 4, 5]),
            ("AM".into(), vec![6, 7, 8, 9]),
            ("MD".into(), vec![10, 11, 12, 13, 14]),
            ("PM".into(), vec![15, 16, 17, 18]),
            ("EV".into(), vec![19, 20, 21, 22, 23, 0, 1, 2]),
        ];
        for t in [
            TimeOfDay::ToWork,
            TimeOfDay::FromWork,
            TimeOfDay::AllTrips,
            TimeOfDay::BusinessDay,
            TimeOfDay::Flat,
        ] {
            let s = t.period_shares(&hours);
            assert!((s.iter().sum::<f64>() - 1.0).abs() < 1e-12, "{t:?}");
        }
        let am = TimeOfDay::ToWork.period_shares(&hours)[1];
        // 11.7 + 14.3 + 7.5 + 2.7 = 36.2 of the column's hours.
        let total: f64 = hourly::HBW_FROM_HOME.iter().sum();
        assert!((am - 36.2 / total).abs() < 1e-12);
        assert!((TimeOfDay::Flat.period_shares(&hours)[4] - 8.0 / 24.0).abs() < 1e-12);
    }
}

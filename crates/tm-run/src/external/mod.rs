//! External travel and trucks: what crosses the region's edge, and the
//! commercial vehicles made inside it. New code, not a port; every factor
//! is in [`factors`] with its source, and every one reaches the planner as
//! a notice.
//!
//! The pieces, each in its own module:
//!
//! - [`stations`]: an external station on each road that leaves the region,
//!   with its daily volume from HPMS or a stated default.
//! - [`through`]: population-based starting shares informed by examples
//!   in NCHRP 716, with Fratar balancing over eligible station pairs.
//! - [`corridor`]: conditional through estimates from paired freeway
//!   crossings and counted ramp access.
//! - [`audit`]: compare physical link flows to station demand.
//! - [`commute`]: LODES commuting across the edge, routed to stations.
//! - [`trucks`]: QRFM truck and commercial vehicle trips, and the gravity
//!   model.
//!
//! **What each station's count is split into.** Its through trips (cars and
//! trucks, respecting class totals at both ends); its trucks with one end
//! inside; the commuters LODES routes to it; and the rest of its cars,
//! which are non-work trips with one end inside. Non-work and truck trips
//! with one end inside are spread over zones by gravity models on the
//! congested drive times of each feedback iteration; commuters go to the
//! zones LODES names.
//!
//! **How this fits the resident model.** The resident model still places
//! every worker at a job inside the region (its choice logic is not
//! changed). For each home zone, the share of residents' primary jobs that
//! LODES puts outside the region is taken out of that zone's work tours and
//! at-work subtours when vehicle trips load the roads
//! ([`work_tour_removal`]), and the LODES commuting trips carry those
//! workers to the boundary instead. Residents also make a share of the
//! non-work trips across the edge
//! ([`factors::NONWORK_RESIDENT_SHARE`], decision 147), which the resident
//! model makes inside; that share comes out of each zone's non-work tours
//! when they load the roads ([`nonwork_removal`]). The resident tables in
//! `results/` are the demand model's own and are not changed.
//!
//! Assignment classes after the resident model's three: `external_auto`
//! (nonresident and through cars, 1 PCE), `commercial_light` (1 PCE),
//! `truck_single_unit` (1.5 PCE), `truck_combination` (2.0 PCE) and
//! `resident_external_auto` (residents crossing the boundary, 1 PCE).

pub(crate) mod audit;
pub mod commute;
pub mod corridor;
pub mod factors;
pub mod setup;
pub mod stations;
pub mod through;
pub mod trucks;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, Table};

use crate::tables::{CsvOut, float};
use factors::{TimeOfDay, TruckClass};
use stations::Station;

/// The assignment classes external and truck travel adds, with their
/// passenger car equivalents.
pub const CLASSES: [(&str, f64); 5] = [
    ("external_auto", 1.0),
    ("commercial_light", 1.0),
    ("truck_single_unit", 1.5),
    ("truck_combination", 2.0),
    ("resident_external_auto", 1.0),
];

pub const RESIDENT_EXTERNAL: usize = 4;

/// Index of a truck class's assignment class in [`CLASSES`].
pub fn truck_class_index(c: TruckClass) -> usize {
    match c {
        TruckClass::Light => 1,
        TruckClass::SingleUnit => 2,
        TruckClass::Combination => 3,
    }
}

/// A station's daily volume, split (both directions).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StationSplit {
    pub through_auto: f64,
    pub through_single_unit: f64,
    pub through_combination: f64,
    /// Trucks with one end inside.
    pub single_unit: f64,
    pub combination: f64,
    /// LODES commuters' vehicle trips through the station.
    pub commute: f64,
    /// Cars left for non-work trips with one end inside.
    pub nonwork: f64,
    /// Commuting vehicle trips beyond the cars the count leaves for trips
    /// with one end inside (the count is not raised to fit them).
    pub commute_over_count: f64,
    /// Through cars that exceed the passenger vehicle margin after
    /// respecting both ends' truck counts. Report separately from commutes.
    #[serde(default)]
    pub through_over_count: f64,
}

/// What the run sets up once for external and truck travel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExternalSetup {
    /// Zones (the stations follow them in the assignment).
    pub zones: usize,
    pub stations: Vec<Station>,
    /// Stations dropped because no zone could reach them or be reached from
    /// them, by label.
    pub stations_dropped: Vec<String>,
    /// Roads that leave the counties and come back, which are not stations
    /// there (see `tm_roadnet::outside`), by label.
    #[serde(default)]
    pub returning_roads: Vec<String>,
    /// Roads that leave the counties and end on one of those, by label.
    #[serde(default)]
    pub ending_roads: Vec<String>,
    /// The returning roads with a long outside stretch
    /// ([`factors::LONG_RETURN_MI`]), by label.
    #[serde(default)]
    pub long_returns: Vec<String>,
    /// Boundary crossings found, and those left out by class.
    pub crossings: usize,
    pub crossings_skipped: BTreeMap<String, usize>,
    pub class_defaults: Vec<stations::ClassDefault>,
    pub population: f64,
    pub through_shares: Vec<f64>,
    pub through: through::ThroughTrips,
    /// Directionally verified station connections. All other stations keep
    /// their ordinary connectors and are flagged in the gate audit.
    #[serde(default)]
    pub gated_stations: Vec<i64>,
    /// Internal zones with both an entering and a leaving path at each
    /// station, without crossing an intermediate verified station.
    #[serde(default)]
    pub reachable_zones: Vec<usize>,
    #[serde(default)]
    pub corridors: Vec<corridor::Corridor>,
    #[serde(default)]
    pub corridor_skips: Vec<String>,
    pub lodes: Option<commute::LodesSplit>,
    /// Display only. The trip calculation uses the original zonal flows.
    #[serde(default)]
    pub outside_counties: Option<commute::OutsideCounties>,
    /// Per zone: share of residents' primary jobs outside the region.
    pub out_share: Vec<f64>,
    pub factors: Option<commute::CommuteFactors>,
    pub commute: commute::CommuteTrips,
    pub split: Vec<StationSplit>,
    /// Per zone: NCHRP 716 home-based nonwork attraction weight.
    pub nonwork_weight: Vec<f64>,
    /// Per truck class (light, single unit, combination), per zone: daily
    /// trip ends the QRFM rates give.
    pub truck_ends: Vec<Vec<f64>>,
    /// Model workers by home zone.
    pub workers: Vec<f64>,
    /// Clock hours of each period, from the pack.
    pub period_hours: Vec<(String, Vec<u32>)>,
    /// Car links outside the core network that station connectors made
    /// usable (one-way carriageways at the edge), sorted.
    pub usable_edge_links: Vec<i64>,
    /// Components that could not be modeled, with the reason.
    pub not_modeled: Vec<String>,
}

impl ExternalSetup {
    /// Zones and stations in the assignment.
    pub fn size(&self) -> usize {
        self.zones + self.stations.len()
    }
}

/// Each OD cell has one vehicle mix at both ends. Start with its mean
/// truck shares. If a class would exceed a station's count, reduce that
/// class on every incident pair by the same factor, using the tighter
/// end of each pair. The remaining through vehicles are cars. Applying
/// the factors simultaneously makes the result independent of traversal
/// order and preserves the directional totals of the balanced OD table.
fn through_classes(stations: &[Station], tt: &through::ThroughTrips) -> Vec<[f64; 3]> {
    let n = stations.len();
    let counts = |s: &Station| [s.single_unit.max(0.0), s.combination.max(0.0)];
    let shares: Vec<_> = stations
        .iter()
        .map(|s| {
            let trucks = counts(s);
            let total = s.aadt.max(trucks[0] + trucks[1]);
            trucks.map(|x| if total > 0.0 { x / total } else { 0.0 })
        })
        .collect();
    let mut pairs = vec![[0.0; 3]; n * n];
    let mut used = vec![[0.0; 2]; n];
    for (k, (&trips, mix)) in tt.trips.iter().zip(&mut pairs).enumerate() {
        let (i, j) = (k / n, k % n);
        for c in 0..2 {
            let trucks = trips * 0.5 * (shares[i][c] + shares[j][c]);
            mix[c + 1] = trucks;
            used[i][c] += trucks;
            used[j][c] += trucks;
        }
    }
    let scale: Vec<[f64; 2]> = stations
        .iter()
        .zip(used)
        .map(|(s, sums)| {
            let cap = counts(s);
            std::array::from_fn(|c| {
                if sums[c] > cap[c] {
                    cap[c] / sums[c]
                } else {
                    1.0
                }
            })
        })
        .collect();
    for (k, mix) in pairs.iter_mut().enumerate() {
        for c in 0..2 {
            mix[c + 1] *= scale[k / n][c].min(scale[k % n][c]);
        }
        mix[0] = (tt.trips[k] - mix[1] - mix[2]).max(0.0);
    }
    // A reserved pair has no traffic to any third station. Its mix was
    // bounded jointly by vehicle type and by observed commuting demand.
    for &(k, mix) in &tt.corridor_mix {
        pairs[k] = mix;
    }
    pairs
}

/// Splits each station's count (see the module notes). `commute_by_station`
/// is the commuters' daily vehicle trips through each station, both
/// directions.
pub fn split_stations(
    stations: &[Station],
    tt: &through::ThroughTrips,
    commute_by_station: &[f64],
) -> Vec<StationSplit> {
    let s = stations.len();
    let mut out = vec![StationSplit::default(); s];
    for (cell, [cars, single, combo]) in through_classes(stations, tt).into_iter().enumerate() {
        for k in [cell / s, cell % s] {
            out[k].through_auto += cars;
            out[k].through_single_unit += single;
            out[k].through_combination += combo;
        }
    }
    for i in 0..s {
        let st = &stations[i];
        let o = &mut out[i];
        o.single_unit = (st.single_unit - o.through_single_unit).max(0.0);
        o.combination = (st.combination - o.through_combination).max(0.0);
        let remaining = st.aadt - st.single_unit - st.combination - o.through_auto;
        o.through_over_count = (-remaining).max(0.0);
        let cars = remaining.max(0.0);
        o.commute = commute_by_station.get(i).copied().unwrap_or(0.0);
        o.nonwork = (cars - o.commute).max(0.0);
        o.commute_over_count = (o.commute - cars).max(0.0);
    }
    out
}

/// One piece of external or truck travel for a day: an `N x N` table over
/// zones and then stations, the class it loads, and its hours.
#[derive(Clone, Debug, PartialEq)]
pub struct Component {
    pub name: &'static str,
    /// Index into [`CLASSES`].
    pub class: usize,
    pub tod: TimeOfDay,
    pub daily: Vec<f64>,
}

/// Trips a gravity model could not place (no path to any destination).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Unplaced {
    pub nonwork: f64,
    pub trucks_external: f64,
    pub trucks_internal: f64,
}

/// External and truck travel for one feedback iteration, on `time`: the
/// `N x N` drive times, minutes, the iteration's demand model read (the
/// mean of its periods).
pub fn components(setup: &ExternalSetup, time: &[f64]) -> (Vec<Component>, Unplaced) {
    let z = setup.zones;
    let s = setup.stations.len();
    let n = z + s;
    assert_eq!(time.len(), n * n, "times cover zones and stations");
    let t = |o: usize, d: usize| time[o * n + d];
    let mut out = Vec::new();
    let mut unplaced = Unplaced::default();
    let blank = || vec![0.0; n * n];

    // Commuting.
    let mut rt = blank();
    let mut rf = blank();
    let mut it = blank();
    let mut ifr = blank();
    for f in &setup.commute.flows {
        let (zi, si) = (f.zone, z + f.station);
        if f.residents {
            rt[zi * n + si] += f.vehicle_trips_each_way;
            rf[si * n + zi] += f.vehicle_trips_each_way;
        } else {
            it[si * n + zi] += f.vehicle_trips_each_way;
            ifr[zi * n + si] += f.vehicle_trips_each_way;
        }
    }
    out.push(Component {
        name: "commute_residents_to_work",
        class: RESIDENT_EXTERNAL,
        tod: TimeOfDay::ToWork,
        daily: rt,
    });
    out.push(Component {
        name: "commute_residents_from_work",
        class: RESIDENT_EXTERNAL,
        tod: TimeOfDay::FromWork,
        daily: rf,
    });
    out.push(Component {
        name: "commute_nonresidents_to_work",
        class: 0,
        tod: TimeOfDay::ToWork,
        daily: it,
    });
    out.push(Component {
        name: "commute_nonresidents_from_work",
        class: 0,
        tod: TimeOfDay::FromWork,
        daily: ifr,
    });

    // Non-work trips with one end inside: half in, half out.
    let (b, c) = factors::NONWORK_GAMMA;
    let mut nw = blank();
    for (k, sp) in setup.split.iter().enumerate() {
        let half = 0.5 * sp.nonwork;
        if half <= 0.0 {
            continue;
        }
        let si = z + k;
        let (inb, lost_in) = trucks::gravity(&[half], &setup.nonwork_weight, &|_, j| {
            trucks::gamma(b, c, t(si, j), factors::MIN_GRAVITY_MINUTES)
        });
        let (outb, lost_out) = trucks::gravity(&[half], &setup.nonwork_weight, &|_, j| {
            trucks::gamma(b, c, t(j, si), factors::MIN_GRAVITY_MINUTES)
        });
        unplaced.nonwork += lost_in + lost_out;
        for j in 0..z {
            nw[si * n + j] += inb[j];
            nw[j * n + si] += outb[j];
        }
    }
    // Use the same share as the internal trip removal. Subtract each
    // resident cell from the original so the split conserves the OD flow.
    let residents = nw
        .iter_mut()
        .map(|v| {
            let part = *v * factors::NONWORK_RESIDENT_SHARE;
            *v -= part;
            part
        })
        .collect();
    out.push(Component {
        name: "nonwork_crossing_residents",
        class: RESIDENT_EXTERNAL,
        tod: TimeOfDay::AllTrips,
        daily: residents,
    });
    out.push(Component {
        name: "nonwork_crossing_nonresidents",
        class: 0,
        tod: TimeOfDay::AllTrips,
        daily: nw,
    });

    // The exact split used for the station report also loads the roads.
    let (mut ta, mut tsu, mut tcu) = (blank(), blank(), blank());
    for (k, [cars, single, combo]) in through_classes(&setup.stations, &setup.through)
        .into_iter()
        .enumerate()
    {
        let cell = (z + k / s) * n + z + k % s;
        ta[cell] = cars;
        tsu[cell] = single;
        tcu[cell] = combo;
    }
    out.push(Component {
        name: "through_auto",
        class: 0,
        tod: TimeOfDay::AllTrips,
        daily: ta,
    });
    out.push(Component {
        name: "through_single_unit",
        class: 2,
        tod: TimeOfDay::Flat,
        daily: tsu,
    });
    out.push(Component {
        name: "through_combination",
        class: 3,
        tod: TimeOfDay::Flat,
        daily: tcu,
    });

    // Trucks with one end inside, then trucks inside the region.
    for class in TruckClass::ALL {
        let ci = truck_class_index(class);
        let ends = &setup.truck_ends[ci - 1];
        let cf = factors::truck_friction(class);
        let mut ext = blank();
        let mut used = vec![0.0; z];
        if class != TruckClass::Light {
            for (k, sp) in setup.split.iter().enumerate() {
                let vol = if class == TruckClass::SingleUnit {
                    sp.single_unit
                } else {
                    sp.combination
                };
                let half = 0.5 * vol;
                if half <= 0.0 {
                    continue;
                }
                let si = z + k;
                let (inb, a) =
                    trucks::gravity(&[half], ends, &|_, j| trucks::exponential(cf, t(si, j)));
                let (outb, bb) =
                    trucks::gravity(&[half], ends, &|_, j| trucks::exponential(cf, t(j, si)));
                unplaced.trucks_external += a + bb;
                for j in 0..z {
                    ext[si * n + j] += inb[j];
                    ext[j * n + si] += outb[j];
                    used[j] += inb[j] + outb[j];
                }
            }
            out.push(Component {
                name: if class == TruckClass::SingleUnit {
                    "external_single_unit"
                } else {
                    "external_combination"
                },
                class: ci,
                tod: TimeOfDay::BusinessDay,
                daily: ext,
            });
        }
        // A zone's own origins (and as many destinations): its trip ends
        // less half the ends trucks crossing the boundary took there.
        let own: Vec<f64> = (0..z).map(|j| (ends[j] - 0.5 * used[j]).max(0.0)).collect();
        let (tab, lost) = trucks::gravity(&own, &own, &|i, j| trucks::exponential(cf, t(i, j)));
        unplaced.trucks_internal += lost;
        let mut ii = blank();
        for i in 0..z {
            for j in 0..z {
                ii[i * n + j] = tab[i * z + j];
            }
        }
        out.push(Component {
            name: match class {
                TruckClass::Light => "internal_light",
                TruckClass::SingleUnit => "internal_single_unit",
                TruckClass::Combination => "internal_combination",
            },
            class: ci,
            tod: TimeOfDay::BusinessDay,
            daily: ii,
        });
    }
    (out, unplaced)
}

/// Vehicle trips by period and class: `[period][class][N x N]`.
pub fn by_period(
    comps: &[Component],
    period_hours: &[(String, Vec<u32>)],
    n: usize,
) -> Vec<Vec<Vec<f64>>> {
    let p = period_hours.len();
    let mut out = vec![vec![vec![0.0; n * n]; CLASSES.len()]; p];
    for c in comps {
        let shares = c.tod.period_shares(period_hours);
        for (k, sh) in shares.iter().enumerate() {
            let m = &mut out[k][c.class];
            for (a, b) in m.iter_mut().zip(&c.daily) {
                *a += sh * b;
            }
        }
    }
    out
}

/// Daily totals by component, in component order.
pub fn totals(comps: &[Component]) -> Vec<(String, f64)> {
    comps
        .iter()
        .map(|c| (c.name.to_string(), c.daily.iter().sum()))
        .collect()
}

/// Vehicles per person trip by mode, the pack's trip-matrix occupancies
/// (`OCC_SHARED2` 2.0 and `OCC_SHARED3` 3.33), and the resident class it
/// loads.
fn resident_class(mode: &str) -> Option<(usize, f64)> {
    match mode {
        "DRIVEALONEFREE" | "DRIVEALONEPAY" => Some((0, 1.0)),
        "SHARED2FREE" | "SHARED2PAY" => Some((1, 1.0 / 2.0)),
        "SHARED3FREE" | "SHARED3PAY" => Some((2, 1.0 / 3.33)),
        _ => None,
    }
}

fn column_i64(t: &Table, c: &str) -> Result<Vec<i64>, String> {
    t.column(c)
        .ok()
        .and_then(Column::to_i64)
        .ok_or_else(|| format!("{}.{c} is missing or not whole numbers", t.name()))
}

fn column_f64(t: &Table, c: &str) -> Result<Vec<f64>, String> {
    t.column(c)
        .ok()
        .and_then(Column::to_f64)
        .ok_or_else(|| format!("{}.{c} is missing or not numeric", t.name()))
}

fn column_text(t: &Table, c: &str) -> Result<Vec<String>, String> {
    let col = t.column(c).map_err(|e| format!("{}.{c}: {e}", t.name()))?;
    Ok((0..col.len())
        .map(|r| crate::tables::cell(col, r))
        .collect())
}

/// The vehicle trips to take out of the resident model's road loading for
/// workers who work outside the region: for every auto trip on a work tour
/// or an at-work subtour, its vehicle trips (as the pack's trip matrices
/// count them: occupancy, tour participants, and the household's sample
/// rate) times the LODES share of its household's home zone that works
/// outside. `[period][resident class][Z x Z]`, periods as `period_hours`.
pub fn work_tour_removal(
    tables: &[Table],
    out_share: &[f64],
    z: usize,
    period_hours: &[(String, Vec<u32>)],
) -> Result<Vec<Vec<Vec<f64>>>, String> {
    let share = |hz: i64| {
        usize::try_from(hz - 1)
            .ok()
            .and_then(|i| out_share.get(i).copied())
            .unwrap_or(0.0)
    };
    removal_by_home_zone(tables, &share, &is_work_purpose, z, period_hours)
}

/// Work tours and at-work subtours, whose trips [`work_tour_removal`]
/// reads.
fn is_work_purpose(p: &str) -> bool {
    p == "work" || p == "atwork"
}

/// Tours whose trips count as non-work for [`nonwork_removal`]: every
/// primary purpose but work, at-work, school, and university (escort,
/// shopping, othmaint, othdiscr, eatout, social in the donor model).
pub fn is_nonwork_purpose(p: &str) -> bool {
    !matches!(p, "work" | "atwork" | "school" | "univ")
}

/// The resident model's vehicle trips on non-work tours by home zone, as
/// the pack's trip matrices count them (occupancy, tour participants, the
/// household's sample rate), over the trips that depart in one of
/// `period_hours`' periods. Index `k` is zone `k + 1`.
pub fn nonwork_vehicle_trips_by_home_zone(
    tables: &[Table],
    z: usize,
    period_hours: &[(String, Vec<u32>)],
) -> Result<Vec<f64>, String> {
    let mut by_zone = vec![0.0; z];
    for_each_auto_trip(
        tables,
        &is_nonwork_purpose,
        period_hours,
        &mut |hz, _, _, _, _, veh, w, rate| {
            if let Some(v) = usize::try_from(hz - 1)
                .ok()
                .and_then(|i| by_zone.get_mut(i))
            {
                *v += veh * w / rate;
            }
            Ok(())
        },
    )?;
    Ok(by_zone)
}

/// Vehicle trips by period, resident class, and origin and destination
/// zone: `[period][resident class][Z x Z]`.
pub type ResidentRemoval = Vec<Vec<Vec<f64>>>;

/// What [`nonwork_removal`] took out, daily vehicle trips.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NonworkRemoval {
    /// The residents' share of non-work trips across the edge
    /// ([`factors::NONWORK_RESIDENT_SHARE`]) times those trips.
    pub asked: f64,
    /// What the resident model's non-work trips could give: in a zone
    /// whose residents make fewer non-work vehicle trips than its share,
    /// all of them.
    pub removed: f64,
}

/// The vehicle trips to take out of the resident model's road loading for
/// residents' non-work trips across the edge (decision 147), as
/// [`work_tour_removal`] does for out-commuters (decision 125).
///
/// `crossing_ends` is each zone's non-work trips across the edge, daily,
/// both directions (both `nonwork_crossing_` components' trips to and from
/// the zone). Residents make [`factors::NONWORK_RESIDENT_SHARE`] of them;
/// the resident model makes those trips inside the region instead. Each
/// zone's part is taken as its residents' (the zone of a crossing trip's
/// inside end standing for the home zone; this program's judgment), and
/// comes out of the vehicle trips on its households' non-work tours in the
/// same proportion, up to all of them. `[period][resident class][Z x Z]`.
pub fn nonwork_removal(
    tables: &[Table],
    crossing_ends: &[f64],
    resident_share: f64,
    z: usize,
    period_hours: &[(String, Vec<u32>)],
) -> Result<(ResidentRemoval, NonworkRemoval), String> {
    let made = nonwork_vehicle_trips_by_home_zone(tables, z, period_hours)?;
    let mut share = vec![0.0; z];
    let mut rec = NonworkRemoval::default();
    for k in 0..z {
        let want = resident_share * crossing_ends.get(k).copied().unwrap_or(0.0);
        rec.asked += want;
        if want > 0.0 && made[k] > 0.0 {
            share[k] = (want / made[k]).min(1.0);
            rec.removed += want.min(made[k]);
        }
    }
    let of = |hz: i64| {
        usize::try_from(hz - 1)
            .ok()
            .and_then(|i| share.get(i).copied())
            .unwrap_or(0.0)
    };
    let out = removal_by_home_zone(tables, &of, &is_nonwork_purpose, z, period_hours)?;
    Ok((out, rec))
}

/// Each zone's non-work trips across the edge, daily, both directions,
/// from both `nonwork_crossing_` components of an `N x N` grid whose first
/// `z` places are zones.
pub fn nonwork_crossing_ends(comps: &[Component], z: usize, n: usize) -> Vec<f64> {
    let mut ends = vec![0.0; z];
    for c in comps
        .iter()
        .filter(|c| c.name.starts_with("nonwork_crossing_"))
    {
        for s in z..n {
            for (j, e) in ends.iter_mut().enumerate() {
                *e += c.daily[s * n + j] + c.daily[j * n + s];
            }
        }
    }
    ends
}

/// Calls `f(home zone, period, class, origin index, destination index,
/// vehicles per person trip, participants, sample rate)` for every auto
/// trip whose tour's primary purpose `keep` accepts and that departs in one
/// of `period_hours`' periods, in trip order.
#[allow(clippy::type_complexity)]
fn for_each_auto_trip(
    tables: &[Table],
    keep: &dyn Fn(&str) -> bool,
    period_hours: &[(String, Vec<u32>)],
    f: &mut dyn FnMut(i64, usize, usize, i64, i64, f64, f64, f64) -> Result<(), String>,
) -> Result<(), String> {
    let find = |name: &str| {
        tables
            .iter()
            .find(|t| t.name() == name)
            .ok_or_else(|| format!("no {name} table"))
    };
    let hh = find("households")?;
    let tours = find("tours")?;
    let trips = find("trips")?;
    let hh_id = hh.index().to_vec();
    let hh_zone = column_i64(hh, "home_zone_id")?;
    let rate = column_f64(hh, "sample_rate")?;
    let mut home: BTreeMap<i64, (i64, f64)> = BTreeMap::new();
    for k in 0..hh.len() {
        home.insert(hh_id[k], (hh_zone[k], rate[k]));
    }
    let tour_ids = tours.index().to_vec();
    let parts = column_f64(tours, "number_of_participants")?;
    let participants: BTreeMap<i64, f64> = tour_ids.iter().copied().zip(parts).collect();
    let mut hour_period = [usize::MAX; 24];
    for (p, (_, hs)) in period_hours.iter().enumerate() {
        for &h in hs {
            hour_period[h as usize % 24] = p;
        }
    }
    let t_hh = column_i64(trips, "household_id")?;
    let t_tour = column_i64(trips, "tour_id")?;
    let purpose = column_text(trips, "primary_purpose")?;
    let mode = column_text(trips, "trip_mode")?;
    // The engine may hold `depart` as a float column: periods are whole
    // hours either way.
    let depart: Vec<i64> = match column_i64(trips, "depart") {
        Ok(v) => v,
        Err(_) => column_f64(trips, "depart")?
            .into_iter()
            .map(|x| x.round() as i64)
            .collect(),
    };
    let o = column_i64(trips, "origin")?;
    let d = column_i64(trips, "destination")?;
    for r in 0..trips.len() {
        if !keep(&purpose[r]) {
            continue;
        }
        let Some((class, veh)) = resident_class(&mode[r]) else {
            continue;
        };
        let Some(&(hz, rate)) = home.get(&t_hh[r]) else {
            return Err(format!("trip row {r} has an unknown household"));
        };
        let p = hour_period[depart[r].rem_euclid(24) as usize];
        if p == usize::MAX {
            continue;
        }
        let w = participants.get(&t_tour[r]).copied().unwrap_or(1.0);
        f(hz, p, class, o[r] - 1, d[r] - 1, veh, w, rate)?;
    }
    Ok(())
}

/// For every auto trip of a tour whose primary purpose `keep` accepts, its
/// vehicle trips times `share(home zone)`, by period, resident class, and
/// origin and destination: `[period][resident class][Z x Z]`.
fn removal_by_home_zone(
    tables: &[Table],
    share: &dyn Fn(i64) -> f64,
    keep: &dyn Fn(&str) -> bool,
    z: usize,
    period_hours: &[(String, Vec<u32>)],
) -> Result<Vec<Vec<Vec<f64>>>, String> {
    let mut out = vec![vec![vec![0.0; z * z]; 3]; period_hours.len()];
    for_each_auto_trip(
        tables,
        keep,
        period_hours,
        &mut |hz, p, class, oi, di, veh, w, rate| {
            let s = share(hz);
            if s <= 0.0 {
                return Ok(());
            }
            if oi < 0 || di < 0 || oi as usize >= z || di as usize >= z {
                return Err(format!("a trip has zones outside 1 to {z}"));
            }
            out[p][class][oi as usize * z + di as usize] += s * veh * w / rate;
            Ok(())
        },
    )?;
    Ok(out)
}

/// The road table, map and HPMS comparisons must use the same reachability
/// rule. A one-way ramp outside the strongly connected core can still link
/// a station to the region. The setup saves the extra IDs in sorted order.
pub(crate) fn assignable(link: &tm_roadnet::CarLink, usable_edge_links: &[i64]) -> bool {
    link.core || usable_edge_links.binary_search(&link.id).is_ok()
}

/// Links usable by assigned traffic: every link a path between centroids
/// can use. `connector_nodes` are the network nodes centroid connectors
/// attach to (zones and stations). A link is usable when its start can be
/// reached from a connector node and its end can reach one, in a direction
/// it carries traffic.
pub fn usable_links(net: &tm_roadnet::RoadNetwork, connector_nodes: &[i64]) -> Vec<bool> {
    let nn = net.car.nodes.len();
    let mut fwd: Vec<Vec<usize>> = vec![Vec::new(); nn];
    let mut bwd: Vec<Vec<usize>> = vec![Vec::new(); nn];
    for l in &net.car.links {
        let (a, b) = ((l.a_node - 1) as usize, (l.b_node - 1) as usize);
        fwd[a].push(b);
        bwd[b].push(a);
        if l.two_way() {
            fwd[b].push(a);
            bwd[a].push(b);
        }
    }
    let reach = |adj: &[Vec<usize>]| {
        let mut seen = vec![false; nn];
        let mut stack: Vec<usize> = Vec::new();
        for &c in connector_nodes {
            let k = (c - 1) as usize;
            if k < nn && !seen[k] {
                seen[k] = true;
                stack.push(k);
            }
        }
        while let Some(x) = stack.pop() {
            for &y in &adj[x] {
                if !seen[y] {
                    seen[y] = true;
                    stack.push(y);
                }
            }
        }
        seen
    };
    let from = reach(&fwd);
    let to = reach(&bwd);
    net.car
        .links
        .iter()
        .map(|l| {
            let (a, b) = ((l.a_node - 1) as usize, (l.b_node - 1) as usize);
            (from[a] && to[b]) || (l.two_way() && from[b] && to[a])
        })
        .collect()
}

/// `results/external_stations.csv`, each row labeled `status`.
pub fn stations_csv(setup: &ExternalSetup, status: &str) -> Vec<u8> {
    let mut out = CsvOut::new(&[
        "station_id",
        "road",
        "side",
        "class",
        "class_from",
        "lon",
        "lat",
        "crossing_links",
        "nodes",
        "hpms_state_fips",
        "hpms_year",
        "hpms_objectid",
        "hpms_aadt",
        "daily_volume",
        "single_unit_trucks",
        "combination_trucks",
        "volume_source",
        "through_share",
        "through_target",
        "through_assigned",
        "through_auto",
        "through_trucks",
        "trucks_one_end_inside",
        "commute_vehicle_trips",
        "nonwork_vehicle_trips",
        "commute_over_count",
        "through_over_count",
        "total_over_count",
        "model_status",
    ]);
    for (k, st) in setup.stations.iter().enumerate() {
        let sp = &setup.split[k];
        let join = |v: &[i64]| {
            v.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        out.row(&[
            st.id.to_string(),
            st.road.clone(),
            st.side.clone(),
            st.class.label().to_string(),
            st.class_from.clone(),
            format!("{:.7}", st.location.lon),
            format!("{:.7}", st.location.lat),
            join(&st.links),
            join(&st.nodes),
            st.count
                .as_ref()
                .map(|c| c.layer.state_fips.clone())
                .unwrap_or_default(),
            st.count
                .as_ref()
                .filter(|c| c.layer.year != 0)
                .map(|c| c.layer.year.to_string())
                .unwrap_or_default(),
            st.count
                .as_ref()
                .map(|c| c.objectid.to_string())
                .unwrap_or_default(),
            st.count
                .as_ref()
                .map(|c| c.aadt.to_string())
                .unwrap_or_default(),
            float(st.aadt),
            float(st.single_unit),
            float(st.combination),
            st.volume_source.clone(),
            float(setup.through_shares[k]),
            float(setup.through.target[k]),
            float(setup.through.achieved[k]),
            float(sp.through_auto),
            float(sp.through_single_unit + sp.through_combination),
            float(sp.single_unit + sp.combination),
            float(sp.commute),
            float(sp.nonwork),
            float(sp.commute_over_count),
            float(sp.through_over_count),
            float(sp.commute_over_count + sp.through_over_count),
            status.to_string(),
        ]);
    }
    out.finish()
}

/// One trip table of components, long form: origin, destination,
/// component, class, daily, and each period. Only cells with trips.
/// Zone IDs are 1 to Z; station IDs follow. Each row is labeled `status`.
pub fn trips_csv(
    comps: &[&Component],
    period_hours: &[(String, Vec<u32>)],
    n: usize,
    status: &str,
) -> Vec<u8> {
    let mut header: Vec<String> = ["origin", "destination", "component", "class", "daily"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for (p, _) in period_hours {
        header.push(format!("trips_{p}"));
    }
    header.push("model_status".into());
    let h: Vec<&str> = header.iter().map(String::as_str).collect();
    let mut out = CsvOut::new(&h);
    for c in comps {
        let shares = c.tod.period_shares(period_hours);
        for o in 0..n {
            for d in 0..n {
                let v = c.daily[o * n + d];
                if v <= 0.0 {
                    continue;
                }
                let mut row = vec![
                    (o + 1).to_string(),
                    (d + 1).to_string(),
                    c.name.to_string(),
                    CLASSES[c.class].0.to_string(),
                    float(v),
                ];
                for s in &shares {
                    row.push(float(v * s));
                }
                row.push(status.to_string());
                out.row(&row);
            }
        }
    }
    out.finish()
}

#[cfg(test)]
mod tests;

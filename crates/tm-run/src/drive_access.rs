//! Road demand for park-and-ride trips. A joint trip row represents one
//! party. Retain the same home-zone share as transit, then load one car
//! per party on the road portion of each selected path, before assignment.
//! The road endpoint is the zone of the lot, as in the drive skim.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, Table};
use tm_roadnet::VehicleClass;
use tm_transit::{DriveAccess, DriveLegLoad, TransitSkimmer, TransitTrip};

use crate::context::{RunContext, read_json};
use crate::outputs::{col_f64, col_i64, find};
use crate::regionbuild::RegionState;
use crate::skims::PERIODS;
use crate::tables::{CsvOut, cell, float};
use crate::transit::{self, TransitInputs, TripRow};
use crate::{Result, RunError, Stage};

pub const CLASS: &str = "resident_park_ride";
pub const FILE: &str = "park_ride_road_legs.csv";
pub const METHOD: &str = "Each party driving to or from transit uses one car. The model assigns that car between the trip end and the zone of the selected parking lot in the departure period of the transit trip. It splits trips over the same minutes as transit routing and removes the same share of trips to outside workplaces. Lot choice uses free-flow road times. Vehicles contribute to road congestion, but changes in congestion do not change the lot choice. Travel within one zone loads no road link. Actual parking supply and the return to the same lot are not enforced.";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Retained parties. The transit report counts people separately.
    pub requested_vehicle_legs: f64,
    pub routed_vehicle_legs: f64,
    pub intrazonal_vehicle_legs: f64,
    pub unrouted_vehicle_legs: f64,
    pub free_flow_skim_miles: f64,
}

pub struct Router {
    inputs: TransitInputs,
    links: DriveAccess,
}

fn failure(text: impl Into<String>) -> RunError {
    RunError::stage(
        Stage::FeedbackLoop,
        format!("park-and-ride access: {}", text.into()),
    )
}

impl Router {
    pub fn prepare(ctx: &mut RunContext<'_>, st: &RegionState) -> Result<Self> {
        let inputs = transit::prepare(ctx, st, Stage::FeedbackLoop, false)?
            .ok_or_else(|| failure("transit skims have drive paths but their feeds are missing"))?;
        let links = read_json(&ctx.state_path(transit::DRIVE_ACCESS_FILE))?;
        Ok(Self { inputs, links })
    }

    pub fn route(&self, tables: &[Table], out_share: &[f64]) -> Result<Legs> {
        let trips = parties(tables, &self.inputs.opts.periods, out_share)?;
        if trips.is_empty() {
            return Ok(Legs::default());
        }
        // Record only the paths that carry this iteration's drive demand.
        // Recording every minute of every possible OD can exceed memory.
        let feeds = self.inputs.feed_inputs();
        let zones = &self.inputs.zones;
        let sk = TransitSkimmer::new(&feeds, zones, self.inputs.opts.clone())
            .map_err(|e| failure(e.to_string()))?;
        let walk = sk.straight_line_walk(zones);
        let (loads, legs) = sk.assign_with_drive_legs(zones, &walk, Some(&self.links), &trips);
        let lost = loads.unloaded.iter().map(|u| u.trips).sum();
        Legs::collect(&legs, trips.iter().map(|t| t.trips).sum(), lost)
    }
}

/// Reuse the transit accounting algorithm, assigning a weight of one
/// party per trip row instead of expanding to the tour's person count.
fn parties(
    tables: &[Table],
    periods: &[tm_transit::Period],
    out_share: &[f64],
) -> Result<Vec<TransitTrip>> {
    let trips = find(tables, "trips")?;
    let column = |name| {
        trips
            .column(name)
            .map_err(|e| failure(format!("trips.{name}: {e}")))
    };
    let modes = column("trip_mode")?;
    if !matches!(modes, Column::Str(_) | Column::Cat { .. }) {
        return Err(failure("trips.trip_mode must contain text or categories"));
    }
    let selected: Vec<_> = (0..trips.len())
        .filter_map(|r| {
            let mode = match modes {
                Column::Str(v) => v[r].as_deref()?,
                Column::Cat {
                    codes, categories, ..
                } => categories.get(codes[r] as usize)?,
                _ => unreachable!("validated mode column"),
            };
            mode.starts_with("DRIVE_").then_some((r, mode))
        })
        .collect();
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let hh = find(tables, "households")?;
    let rates: BTreeMap<_, _> = hh
        .index()
        .iter()
        .copied()
        .zip(col_f64(hh, "sample_rate")?)
        .collect();
    let homes: BTreeMap<_, _> = hh
        .index()
        .iter()
        .copied()
        .zip(col_i64(hh, "home_zone_id")?)
        .collect();
    let household = col_i64(trips, "household_id")?;
    let tours = col_i64(trips, "tour_id")?;
    let origin = col_i64(trips, "origin")?;
    let destination = col_i64(trips, "destination")?;
    let depart = col_f64(trips, "depart")?;
    let outbound = col_i64(trips, "outbound")?;
    let purpose = column("primary_purpose")?;
    let mut rows = Vec::with_capacity(selected.len());
    for (r, mode) in selected {
        let id = household[r];
        let home = *homes
            .get(&id)
            .ok_or_else(|| failure(format!("unknown household {id}")))?;
        if !(1..=out_share.len() as i64).contains(&home) && !out_share.is_empty() {
            return Err(failure(format!("household {id} has an unknown home zone")));
        }
        if !(0.0..=47.0).contains(&depart[r])
            || depart[r].fract() != 0.0
            || !matches!(outbound[r], 0 | 1)
        {
            return Err(failure(format!(
                "trip {} has an invalid departure or direction",
                trips.index()[r]
            )));
        }
        if tm_transit::assign::path_for_trip_mode(mode, outbound[r] == 1).is_none() {
            return Err(failure(format!("unknown transit trip mode {mode}")));
        }
        rows.push(TripRow {
            household_id: id,
            home_zone_id: home,
            tour_id: tours[r],
            primary_purpose: cell(purpose, r),
            trip_mode: mode.to_string(),
            origin: origin[r],
            destination: destination[r],
            depart: depart[r] as i32,
            outbound: outbound[r] == 1,
        });
    }
    transit::accounted_transit_trips(&rows, &rates, &BTreeMap::new(), periods, out_share)
        .map(|(trips, _)| trips)
        .map_err(failure)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    period: usize,
    origin: i64,
    destination: i64,
    lot: String,
    path: String,
    transit_origin: i64,
    transit_destination: i64,
}

#[derive(Default)]
pub struct Legs {
    pub record: Record,
    // Daily vehicles and vehicle-miles on the lot selection skims.
    cells: BTreeMap<Key, (f64, f64)>,
}

impl Legs {
    fn collect(legs: &[DriveLegLoad], requested: f64, lost: f64) -> Result<Self> {
        let mut out = Self::default();
        let record = &mut out.record;
        record.requested_vehicle_legs = requested;
        record.unrouted_vehicle_legs = lost;
        for leg in legs {
            let period = PERIODS
                .iter()
                .position(|p| *p == leg.period)
                .ok_or_else(|| failure(format!("unknown period {}", leg.period)))?;
            if !(leg.trips.is_finite()
                && leg.trips >= 0.0
                && leg.drive_miles.is_finite()
                && leg.drive_miles >= 0.0)
            {
                return Err(failure("non-finite or negative vehicle weight or distance"));
            }
            let key = Key {
                period,
                origin: leg.origin,
                destination: leg.destination,
                lot: leg.lot_id.clone(),
                path: leg.path.clone(),
                transit_origin: leg.transit_origin,
                transit_destination: leg.transit_destination,
            };
            let (v, mi) = out.cells.entry(key).or_default();
            *v += leg.trips;
            *mi += leg.trips * leg.drive_miles;
        }
        for (key, (v, mi)) in &out.cells {
            record.routed_vehicle_legs += v;
            record.free_flow_skim_miles += mi;
            if key.origin == key.destination {
                record.intrazonal_vehicle_legs += v;
            }
        }
        let diff = (requested - lost - record.routed_vehicle_legs).abs();
        if !diff.is_finite() || diff > 1e-9 * requested.max(1.0) {
            return Err(failure(format!(
                "{} routed and {lost} unrouted legs for {requested} trips",
                record.routed_vehicle_legs
            )));
        }
        Ok(out)
    }

    /// Add the same class every iteration, including empty samples. This
    /// keeps the class order fixed during averaging and after a resume.
    pub fn append(&self, periods: &mut [Vec<VehicleClass>], zones: usize, n: usize) -> Result<()> {
        if periods.len() != PERIODS.len() || n < zones {
            return Err(failure("assignment dimensions do not cover the road legs"));
        }
        for period in periods.iter_mut() {
            period.push(VehicleClass {
                name: CLASS.to_string(),
                pce: 1.0,
                trips: vec![0.0; n * n],
            });
        }
        for (k, (v, _)) in &self.cells {
            let ix = |z: i64| {
                if (1..=zones as i64).contains(&z) {
                    Ok(z as usize - 1)
                } else {
                    Err(failure(format!(
                        "lot {} references an unknown road zone {z}",
                        k.lot
                    )))
                }
            };
            let cell = ix(k.origin)? * n + ix(k.destination)?;
            periods[k.period].last_mut().expect("class appended").trips[cell] += v;
        }
        Ok(())
    }

    pub fn csv(&self, status: &str) -> Vec<u8> {
        let mut out = CsvOut::new(&[
            "period",
            "road_origin",
            "road_destination",
            "lot_id",
            "path",
            "transit_origin",
            "transit_destination",
            "vehicle_legs",
            "within_zone",
            "free_flow_skim_vehicle_miles",
            "model_status",
        ]);
        for (k, (v, mi)) in &self.cells {
            out.row(&[
                PERIODS[k.period].into(),
                k.origin.to_string(),
                k.destination.to_string(),
                k.lot.clone(),
                k.path.clone(),
                k.transit_origin.to_string(),
                k.transit_destination.to_string(),
                float(*v),
                (k.origin == k.destination).to_string(),
                float(*mi),
                status.into(),
            ]);
        }
        out.finish()
    }
}

#[cfg(test)]
mod tests;

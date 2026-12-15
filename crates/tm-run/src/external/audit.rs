//! Compare actual station trip ends to physical traffic across the boundary.
//! The daily volumes include all other paths that use those links.

use std::collections::BTreeSet;

use serde::Serialize;
use tm_roadnet::VehicleClass;

use super::ExternalSetup;
use crate::context::{RunContext, write_file};
use crate::feedback::FeedbackResult;
use crate::tables::{CsvOut, float};
use crate::{RunError, Stage};

pub const STATIONS: &str = "station_crossings.csv";
pub const RAMPS: &str = "freeway_ramps.csv";
const METHOD: &str = "Station demand counts the trip ends sent to assignment, excluding trips the model could not place. A through trip counts once at each end. Assigned crossings include every vehicle on the station links. Trips with a station endpoint cannot pass through another verified station. At verified crossings, traffic above station demand comes from trips between local zones that use roads outside the region. Both use the average of the same full-population iterations. Counts and estimated daily volumes used to size demand are accounting checks. They cannot independently validate the model.";

/// Count the two ends of each OD exactly as sent to assignment. A
/// through trip contributes once at each of its two boundary stations.
pub fn station_demand(
    periods: &[Vec<VehicleClass>],
    zones: usize,
    n: usize,
) -> Result<Vec<f64>, String> {
    if n < zones || n.checked_mul(n).is_none() {
        return Err("invalid station and zone dimensions".into());
    }
    let mut totals = vec![0.0; n - zones];
    for c in periods.iter().flatten() {
        let a = &c.trips;
        if a.len() != n * n {
            return Err("wrong dimensions for station trip accounting".into());
        }
        for (k, total) in totals.iter_mut().enumerate() {
            let i = zones + k;
            if a[i * n + i] != 0.0 {
                return Err(format!("station {} has trips to itself", i + 1));
            }
            for j in 0..n {
                for x in [a[i * n + j], a[j * n + i]] {
                    if !x.is_finite() || x < 0.0 {
                        return Err(format!("invalid vehicle demand at station {}", i + 1));
                    }
                    *total += x;
                }
            }
        }
    }
    Ok(totals)
}

#[derive(Default, Serialize)]
struct Totals {
    stations: usize,
    directionally_connected: usize,
    daily_volume_used: f64,
    final_trip_ends: f64,
    mean_trip_ends: f64,
    assigned_crossings: f64,
    assigned_minus_demand: f64,
    sum_absolute_differences: f64,
    gated_stations_below_demand: Vec<i64>,
}

#[derive(Serialize)]
struct Gate {
    station_id: i64,
    daily_volume_used: f64,
    mean_trip_ends: f64,
    assigned_crossings: f64,
    assigned_minus_demand: f64,
}

struct Audit {
    totals: Totals,
    corridor_gates: Vec<Gate>,
    ramp_totals: Vec<serde_json::Value>,
    station_csv: Vec<u8>,
    ramp_csv: Vec<u8>,
}

fn crossing_flow(id: i64, daily: &[f64]) -> Result<f64, String> {
    let value = usize::try_from(id)
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| daily.get(i))
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0);
    value.ok_or_else(|| format!("missing or invalid boundary link volume for link {id}"))
}

fn ids(items: &[i64]) -> String {
    items
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

fn collect(
    e: &ExternalSetup,
    daily: &[f64],
    iterations: &[&[f64]],
    status: &str,
) -> Result<Audit, String> {
    let last = iterations
        .last()
        .ok_or("no station demand in the reported average")?;
    if iterations
        .iter()
        .any(|a| a.len() != e.stations.len() || a.iter().any(|x| !x.is_finite() || *x < 0.0))
    {
        return Err("station trip ends are incomplete or invalid".into());
    }
    let mut stations = CsvOut::new(&[
        "station_id",
        "road",
        "crossing_links",
        "directionally_connected",
        "internal_zones_reachable_both_ways",
        "total_internal_zones",
        "hpms_state_fips",
        "hpms_year",
        "hpms_objectid",
        "hpms_raw_aadt",
        "volume_source",
        "daily_volume_used",
        "final_trip_ends",
        "iterations_averaged",
        "mean_trip_ends",
        "assigned_crossings",
        "assigned_minus_demand",
        "assigned_minus_daily_volume_used",
        "corridor_reservation",
        "model_status",
    ]);
    let mut ramps = CsvOut::new(&[
        "freeway",
        "station_a",
        "station_b",
        "link_id",
        "movement",
        "hpms_state_fips",
        "hpms_year",
        "hpms_route_id",
        "hpms_objectids",
        "hpms_aadt",
        "assigned_vehicles",
        "assigned_minus_aadt",
        "used_for_reservation",
        "model_status",
    ]);
    let mut totals = Totals::default();
    let mut corridor_gates = Vec::new();
    let mut used = BTreeSet::new();
    for (k, s) in e.stations.iter().enumerate() {
        if s.id != (e.zones + k + 1) as i64 || s.links.is_empty() {
            return Err(format!(
                "station {} has an inconsistent index or no crossing",
                s.id
            ));
        }
        let mut assigned = 0.0;
        for &id in &s.links {
            if !used.insert(id) {
                return Err(format!("crossing link {id} appears more than once"));
            }
            assigned += crossing_flow(id, daily)?;
        }
        let demand = iterations.iter().map(|a| a[k]).sum::<f64>() / iterations.len() as f64;
        let difference = assigned - demand;
        let gated = e.gated_stations.contains(&s.id);
        let corridor = e.corridors.iter().find(|c| c.station_ids.contains(&s.id));
        if corridor.is_some() {
            corridor_gates.push(Gate {
                station_id: s.id,
                daily_volume_used: s.aadt,
                mean_trip_ends: demand,
                assigned_crossings: assigned,
                assigned_minus_demand: difference,
            });
        }
        totals.stations += 1;
        totals.directionally_connected += usize::from(gated);
        totals.daily_volume_used += s.aadt;
        totals.final_trip_ends += last[k];
        totals.mean_trip_ends += demand;
        totals.assigned_crossings += assigned;
        totals.assigned_minus_demand += difference;
        totals.sum_absolute_differences += difference.abs();
        // A constrained OD must traverse its gate. Ignore only floating
        // point accumulation noise, at most 1e-6 vehicles per day here.
        if gated && difference < -1e-6 {
            totals.gated_stations_below_demand.push(s.id);
        }
        let c = s.count.as_ref();
        stations.row(&[
            s.id.to_string(),
            s.road.clone(),
            ids(&s.links),
            gated.to_string(),
            e.reachable_zones
                .get(k)
                .map(usize::to_string)
                .unwrap_or_default(),
            e.zones.to_string(),
            c.map(|x| x.layer.state_fips.clone()).unwrap_or_default(),
            c.filter(|x| x.layer.year > 0)
                .map(|x| x.layer.year.to_string())
                .unwrap_or_default(),
            c.map(|x| x.objectid.to_string()).unwrap_or_default(),
            c.map(|x| x.aadt.to_string()).unwrap_or_default(),
            s.volume_source.clone(),
            float(s.aadt),
            float(last[k]),
            iterations.len().to_string(),
            float(demand),
            float(assigned),
            float(difference),
            float(assigned - s.aadt),
            corridor.is_some_and(|c| c.applied).to_string(),
            status.into(),
        ]);
    }
    let mut ramp_totals = Vec::new();
    for c in &e.corridors {
        let mut assigned = 0.0;
        for r in &c.ramps {
            let vehicles = crossing_flow(r.link_id, daily)?;
            assigned += vehicles;
            ramps.row(&[
                c.road.clone(),
                c.station_ids[0].to_string(),
                c.station_ids[1].to_string(),
                r.link_id.to_string(),
                if r.entering { "entrance" } else { "exit" }.into(),
                c.layer.state_fips.clone(),
                c.layer.year.to_string(),
                r.route_id.clone(),
                ids(&r.objectids),
                r.aadt.to_string(),
                float(vehicles),
                float(vehicles - r.aadt as f64),
                c.applied.to_string(),
                status.into(),
            ]);
        }
        ramp_totals.push(serde_json::json!({
            "station_ids": c.station_ids,
            "assigned_vehicles": assigned,
            "assigned_minus_aadt": assigned - c.ramp_aadt as f64
        }));
    }
    Ok(Audit {
        totals,
        corridor_gates,
        ramp_totals,
        station_csv: stations.finish(),
        ramp_csv: ramps.finish(),
    })
}

pub fn write(
    ctx: &mut RunContext<'_>,
    e: &ExternalSetup,
    fb: &FeedbackResult,
    daily: &[f64],
) -> crate::Result<serde_json::Value> {
    let err = |message: &str| {
        RunError::stage(
            Stage::WriteOutputs,
            format!("Station accounting failed. {message}"),
        )
    };
    let start = fb
        .iterations
        .len()
        .checked_sub(fb.iterations_averaged)
        .ok_or_else(|| err("Invalid average length."))?;
    let rows = &fb.iterations[start..];
    let mut ends = Vec::with_capacity(rows.len());
    for (k, row) in rows.iter().enumerate() {
        if row.sample_share != 1.0 || row.phase != rows[0].phase || row.iterations_averaged != k + 1
        {
            return Err(err(
                "The station and link averages cover different iterations.",
            ));
        }
        ends.push(
            row.external
                .as_ref()
                .ok_or_else(|| err("Missing station demand."))?
                .station_trip_ends
                .as_slice(),
        );
    }
    let audit = collect(e, daily, &ends, &ctx.model_status).map_err(|s| err(&s))?;
    write_file(&ctx.paths.results.join(STATIONS), audit.station_csv)?;
    write_file(&ctx.paths.results.join(RAMPS), audit.ramp_csv)?;
    if !audit.totals.gated_stations_below_demand.is_empty() {
        ctx.warning("station-crossings", format!(
            "Assigned crossings fall below modeled trip ends at directionally connected stations {}. Review station_crossings.csv before interpreting these volumes.",
            ids(&audit.totals.gated_stations_below_demand)
        ));
    }
    Ok(serde_json::json!({
        "method": METHOD,
        "iterations_averaged": rows.len(),
        "terminal_routing": true,
        "stations_without_zone_access": e.stations_dropped,
        "stations_serving_part_of_region": e.reachable_zones.iter().filter(|&&v| v < e.zones).count(),
        "totals": audit.totals,
        "corridor_gates": audit.corridor_gates,
        "ramp_totals": audit.ramp_totals,
        "station_file": STATIONS,
        "ramp_file": RAMPS,
    }))
}

#[cfg(test)]
mod tests;

//! The vehicles option in runs (decision 153): the pack's
//! `options/vehicles`, which adds ActivitySim's `vehicle_type_choice` and
//! `vehicle_allocation` and prices driving at the allocated vehicle's
//! operating cost (`packs/mtc-tm1/options/vehicles/README.md`).
//!
//! - [`crate::RunOptions::vehicles`], `travel-model run --vehicles`, and a
//!   run-screen checkbox; off by default. Recorded in `run.json` and the run
//!   key under [`crate::options::RECORD_KEY`], so it is inside
//!   `results_sha256`.
//! - Refused with telecommute frequency ([`REFUSE_WITH_TELECOMMUTE`]): both
//!   options replace the model list, and no folder combining them is built.
//! - The run writes `vehicle_type_choice.yaml` in its override folder with
//!   `inherit_settings: True` and the region's `CBSA`, `MSA_POP`, and
//!   `CHARGERS_PER_CAP` ([`RegionalConstants`]).
//! - `results/vehicles.csv` has one row per household vehicle
//!   ([`results_table`]); `summary.json` has the fleet and vehicle miles by
//!   fuel type ([`summary_json`]).
//!
//! Batches: the operating cost a tour reads is
//! `vehicles.groupby('vehicle_type')['auto_operating_cost'].mean()` over the
//! vehicles table the engine holds, which in a batched run is the batch's.
//! Every vehicle of a type has the same cost, so the mean differs from the
//! whole population's only in rounding, by up to 2.2e-16 relative
//! (decision 153). Batch boundaries are fixed by household ID and the run's
//! households per batch (`feedback.households_per_chunk`, in `run.json` and
//! the run key), never by the thread count, so a run gives the same bytes at
//! any thread count. [`BATCH_NOTE`] tells the planner what a different batch
//! size can change.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, Table};

/// The pack option.
pub const OPTION: &str = "vehicles";
/// The run option's key under [`crate::options::RECORD_KEY`], and the
/// section of `summary.json`.
pub const KEY: &str = "vehicles";

/// What the planner reads about the option, on the run screen, in the
/// run's notices, and in `summary.json`.
pub const TEXT: &str = "Household vehicle types, and which vehicle each tour uses, come from models borrowed from ActivitySim's MTC extended example and are uncalibrated. The fleet is a 2017 fleet: no vehicle is newer than model year 2017, and electric ranges and prices are 2017 values. Use the fuel shares for comparing scenarios, not as a forecast.";

/// Why a run with telecommute frequency and vehicles is refused.
pub const REFUSE_WITH_TELECOMMUTE: &str = "Household vehicles (--vehicles) and telecommute frequency (--telecommute) cannot be used in the same run yet: both options replace the demand model's list of steps, and the pack has no folder that combines them and has been checked against ActivitySim. Run them separately.";

/// What a batched run can differ in, said in the run's notices and in
/// `summary.json` when the option is on.
pub const BATCH_NOTE: &str = "With household vehicles on, tour and trip mode choice price driving at the average operating cost of the vehicle type the tour uses, averaged over the vehicles of the household batch being simulated (about 2,000 households, fixed by household ID). Every vehicle of one type has the same cost, so the batch average differs from the whole-population average only in its last binary digit (up to 2.2 parts in ten quadrillion). The batches do not depend on the thread count, so the same seed gives the same results at any thread count. A run with a different batch size, or one engine running every household, can differ from this run only where a random draw falls within that distance of a choice boundary.";

/// The `CONSTANTS` of the option's `vehicle_type_choice.yaml` (the Bay
/// Area's), for the override and the run's record.
pub const BAY_AREA_CBSA: &str = "SFO";
pub const BAY_AREA_MSA_POP: i64 = 3_320_000;
pub const BAY_AREA_CHARGERS_PER_CAP: f64 = 0.000721205;

/// `CBSA` for a region outside the nine regions the coefficients carry
/// constants for: any value other than theirs turns them all off.
pub const NO_CBSA: &str = "none";

/// Fuel types in the option's alternatives (`vehicle_type_choice.yaml`,
/// `combinatorial_alts.fuel_type`), in its order.
pub const FUELS: [&str; 5] = ["Gas", "Diesel", "Hybrid", "PEV", "BEV"];
/// Body types, in the same file's order.
pub const BODIES: [&str; 5] = ["Car", "Van", "SUV", "Pickup", "Motorcycle"];
/// The vehicle-miles key for a tour that uses a vehicle from outside the
/// household (`vehicle_allocation`'s `non_hh_veh`): fuel unknown.
pub const OUTSIDE_VEHICLE: &str = "non_hh_veh";
/// The vehicle-miles key for an auto trip on a tour with no vehicle (a
/// tour whose own mode uses none, such as ride hailing): fuel unknown.
pub const NO_VEHICLE: &str = "no_vehicle_on_tour";

/// A plain name for a fuel type or vehicle-miles key.
pub fn fuel_label(key: &str) -> &str {
    match key {
        "Gas" => "gasoline",
        "Diesel" => "diesel",
        "Hybrid" => "hybrid",
        "PEV" => "plug-in hybrid",
        "BEV" => "battery electric",
        OUTSIDE_VEHICLE => "unknown: a vehicle from outside the household",
        NO_VEHICLE => "unknown: the tour has no vehicle",
        other => other,
    }
}

/// The three regional constants a run sets, with where each came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionalConstants {
    pub cbsa: String,
    pub cbsa_source: String,
    pub msa_pop: i64,
    pub msa_pop_source: String,
    pub chargers_per_cap: f64,
    pub chargers_per_cap_source: String,
}

/// The region's constants. `persons` is the run's synthesized population
/// (households and noninstitutional group quarters), built from the ACS
/// 5-year release ending in `acs_year`.
///
/// - `CBSA`: [`NO_CBSA`]. The run does not read OMB's delineation of
///   metropolitan areas, so it cannot place a region in one of the nine
///   regions the coefficients carry constants for.
/// - `MSA_POP`: the region's own population, for the same reason. The
///   coefficients read it only as "below 1 million"
///   (`vehicle_type_choice_op4.csv:135-141`).
/// - `CHARGERS_PER_CAP`: the Bay Area value. The Alternative Fuels Data
///   Center's station data come through an API that needs a key, or a
///   download form that asks for a name and email address (checked
///   2026-11-17), and the run downloads nothing that needs either.
pub fn regional_constants(persons: usize, acs_year: u16) -> RegionalConstants {
    RegionalConstants {
        cbsa: NO_CBSA.into(),
        cbsa_source: format!(
            "Set to \"{NO_CBSA}\", which turns off the constants of all nine regions the coefficients were estimated with (San Francisco and San Jose, San Diego, Atlanta, Seattle, Detroit, Minneapolis, Washington DC, Oregon, Ohio). The run does not read OMB's delineation of metropolitan areas, so it cannot tell whether the region belongs to one of them. [VERIFY: a region inside one of those nine areas should set its code instead.]"
        ),
        msa_pop: persons as i64,
        msa_pop_source: format!(
            "The region's own population, {persons} persons in households and noninstitutional group quarters, as the run synthesized it from the ACS 5-year estimates ending in {acs_year}. The run does not read OMB's delineation of metropolitan areas, so this is not a metropolitan area's population. The coefficients use it only to test whether the area has fewer than 1 million people, which turns on terms for small areas. [VERIFY: if the region is part of a metropolitan or micropolitan area of 1 million or more, that area's population belongs here.]"
        ),
        chargers_per_cap: BAY_AREA_CHARGERS_PER_CAP,
        chargers_per_cap_source: format!(
            "The Bay Area value the option ships with ({BAY_AREA_CHARGERS_PER_CAP}), kept. Public charging counts come from the U.S. Department of Energy's Alternative Fuels Data Center station locator, whose data are downloaded through an API that needs a key or through a form that asks for a name and email address (afdc.energy.gov/data_download, read 2026-11-17); this program downloads nothing that needs either. [VERIFY: public charging ports or stations in the region divided by its population, and whether the coefficient was estimated with ports or stations, and over what area.]"
        ),
    }
}

/// The override `vehicle_type_choice.yaml` the run writes in its override
/// folder: `inherit_settings: True` and the three constants. The engine
/// backfills top-level keys, so `CONSTANTS` must carry all three.
pub fn override_yaml(c: &RegionalConstants) -> String {
    format!(
        "# Written by travel-model for this run (the vehicles option). Every other\n\
         # setting comes from the pack's options/vehicles/vehicle_type_choice.yaml.\n\
         inherit_settings: True\n\
         CONSTANTS:\n  \
           CBSA: {}\n  \
           MSA_POP: {}\n  \
           CHARGERS_PER_CAP: {}\n",
        c.cbsa, c.msa_pop, c.chargers_per_cap
    )
}

/// What the run records about the option in `run.json` and the run key.
pub fn record_json(pack_options: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "pack_options_searched": pack_options,
        "coefficients": "ActivitySim 1.6.0 prototype_mtc_extended vehicle_type_choice and vehicle_allocation, uncalibrated",
        "fleet_year": 2017,
        "regional_constants": "vehicle_type_choice.yaml in inputs/configs_override (CBSA, MSA_POP, CHARGERS_PER_CAP)",
    })
}

/// The parts of a vehicle type (`vehicle_type_choice.py:305-309`:
/// `body_type`, `age`, and `fuel_type` joined by `_`).
pub fn split_type(vt: &str) -> Option<(&str, u32, &str)> {
    let mut parts = vt.splitn(3, '_');
    let body = parts.next()?;
    let age = parts.next()?.parse().ok()?;
    let fuel = parts.next()?;
    (!body.is_empty() && !fuel.is_empty() && !fuel.contains('_')).then_some((body, age, fuel))
}

fn text_cells(t: &Table, name: &str) -> Result<Vec<String>, String> {
    let c = t
        .column(name)
        .map_err(|e| format!("{}.{name}: {e}", t.name()))?;
    Ok((0..c.len()).map(|r| crate::tables::cell(c, r)).collect())
}

/// `results/vehicles.csv` as a table: one row per household vehicle, by
/// vehicle ID (`household_id * 10 + vehicle_num`), with the household, the
/// vehicle number, the body type, age, and fuel type, the operating cost
/// in cents per mile, MPG (or its electric equivalent), the electric range
/// in miles, and the vehicle type they were read from.
pub fn results_table(v: &Table) -> Result<Table, String> {
    let types = text_cells(v, "vehicle_type")?;
    let mut body = Vec::with_capacity(types.len());
    let mut age = Vec::with_capacity(types.len());
    let mut fuel = Vec::with_capacity(types.len());
    for (r, t) in types.iter().enumerate() {
        let (b, a, f) = split_type(t).ok_or_else(|| {
            format!(
                "vehicle {} has vehicle type {t:?}, not body_age_fuel",
                v.index()[r]
            )
        })?;
        body.push(Some(b.to_string()));
        age.push(a as i64);
        fuel.push(Some(f.to_string()));
    }
    let mut out = Table::new("vehicles", v.index_name(), v.index().to_vec());
    let copy = |out: &mut Table, name: &str| -> Result<(), String> {
        let c = v
            .column(name)
            .map_err(|e| format!("vehicles.{name}: {e}"))?;
        out.set(name, c.clone()).map_err(|e| e.to_string())
    };
    copy(&mut out, "household_id")?;
    copy(&mut out, "vehicle_num")?;
    out.set("body_type", Column::Str(body))
        .map_err(|e| e.to_string())?;
    out.set("age", Column::I64(age))
        .map_err(|e| e.to_string())?;
    out.set("fuel_type", Column::Str(fuel))
        .map_err(|e| e.to_string())?;
    copy(&mut out, "auto_operating_cost")?;
    copy(&mut out, "MPG")?;
    copy(&mut out, "Range")?;
    out.set(
        "vehicle_type",
        Column::Str(types.into_iter().map(Some).collect()),
    )
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// One cell of the fleet: vehicles of one body type, fuel type, and age.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FleetCell {
    pub body_type: String,
    pub fuel_type: String,
    pub age: u32,
    pub vehicles: usize,
}

/// The run's fleet and vehicle miles by fuel type.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VehicleStats {
    pub vehicles: usize,
    /// Body type, fuel type, age; sorted.
    pub fleet: Vec<FleetCell>,
    /// Auto vehicle miles from trips by fuel key ([`FUELS`],
    /// [`OUTSIDE_VEHICLE`], [`NO_VEHICLE`]).
    pub vehicle_miles_by_fuel: BTreeMap<String, f64>,
    pub vehicle_trips_by_fuel: BTreeMap<String, f64>,
}

/// The fleet from the vehicles table.
pub fn fleet(v: &Table) -> Result<VehicleStats, String> {
    let mut cells: BTreeMap<(String, String, u32), usize> = BTreeMap::new();
    for t in text_cells(v, "vehicle_type")? {
        let (b, a, f) = split_type(&t).ok_or_else(|| format!("vehicle type {t:?}"))?;
        *cells.entry((b.into(), f.into(), a)).or_default() += 1;
    }
    Ok(VehicleStats {
        vehicles: v.len(),
        fleet: cells
            .into_iter()
            .map(|((body_type, fuel_type, age), vehicles)| FleetCell {
                body_type,
                fuel_type,
                age,
                vehicles,
            })
            .collect(),
        ..VehicleStats::default()
    })
}

/// The vehicle-miles key of each tour, from `tours.selected_vehicle`: the
/// vehicle type's fuel, [`OUTSIDE_VEHICLE`], or [`NO_VEHICLE`] when the
/// cell is empty.
pub fn tour_fuels(tours: &Table) -> Result<BTreeMap<i64, String>, String> {
    let sel = text_cells(tours, "selected_vehicle")?;
    let mut out = BTreeMap::new();
    for (id, s) in tours.index().iter().zip(sel) {
        let key = if s.is_empty() {
            NO_VEHICLE.to_string()
        } else if s == OUTSIDE_VEHICLE {
            OUTSIDE_VEHICLE.to_string()
        } else {
            split_type(&s)
                .map(|(_, _, f)| f.to_string())
                .ok_or_else(|| format!("tour {id} has selected_vehicle {s:?}"))?
        };
        out.insert(*id, key);
    }
    Ok(out)
}

fn share(n: f64, of: f64) -> f64 {
    if of > 0.0 { n / of } else { 0.0 }
}

/// Orders keys as [`FUELS`] lists them, then the unknowns, then others.
fn fuel_rank(k: &str) -> (usize, String) {
    let pos = FUELS.iter().position(|f| *f == k).unwrap_or(match k {
        OUTSIDE_VEHICLE => FUELS.len(),
        NO_VEHICLE => FUELS.len() + 1,
        _ => FUELS.len() + 2,
    });
    (pos, k.to_string())
}

/// A key in the option's order: its position, then its name.
type Ranked = (usize, String);

fn body_rank(k: &str) -> (usize, String) {
    (
        BODIES.iter().position(|b| *b == k).unwrap_or(BODIES.len()),
        k.to_string(),
    )
}

/// The `vehicles` section of `summary.json`.
pub fn summary_json(
    s: &VehicleStats,
    households: usize,
    regional: &RegionalConstants,
) -> serde_json::Value {
    let n = s.vehicles as f64;
    let hh = households as f64;
    let mut by_fuel: BTreeMap<(usize, String), (usize, usize)> = BTreeMap::new();
    let mut by_body: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut by_body_fuel: BTreeMap<(Ranked, Ranked), usize> = BTreeMap::new();
    for c in &s.fleet {
        let e = by_fuel.entry(fuel_rank(&c.fuel_type)).or_default();
        e.0 += c.vehicles;
        e.1 += c.vehicles * c.age as usize;
        *by_body.entry(body_rank(&c.body_type)).or_default() += c.vehicles;
        *by_body_fuel
            .entry((body_rank(&c.body_type), fuel_rank(&c.fuel_type)))
            .or_default() += c.vehicles;
    }
    let total_age: usize = by_fuel.values().map(|x| x.1).sum();
    let miles_total: f64 = s.vehicle_miles_by_fuel.values().sum();
    let mut miles: Vec<(&String, &f64)> = s.vehicle_miles_by_fuel.iter().collect();
    miles.sort_by_key(|(k, _)| fuel_rank(k));
    serde_json::json!({
        "about": "Household vehicles from the pack's vehicles option (ActivitySim 1.6.0 prototype_mtc_extended vehicle_type_choice and vehicle_allocation, uncalibrated): the fleet by body type, fuel type, and age, and daily vehicle miles by the fuel of the vehicle each tour uses. One row per vehicle is in results/vehicles.csv (operating cost in cents per mile, 2017 values from the option's vehicle_type_data.csv).",
        "what_it_means": TEXT,
        "households": households,
        "vehicles": s.vehicles,
        "vehicles_per_household": share(n, hh),
        "mean_age_years": share(total_age as f64, n),
        "by_fuel_type": by_fuel.iter().map(|((_, f), (v, age))| serde_json::json!({
            "fuel_type": f,
            "label": fuel_label(f),
            "vehicles": v,
            "share": share(*v as f64, n),
            "per_household": share(*v as f64, hh),
            "mean_age_years": share(*age as f64, *v as f64),
        })).collect::<Vec<_>>(),
        "by_body_type": by_body.iter().map(|((_, b), v)| serde_json::json!({
            "body_type": b,
            "vehicles": v,
            "share": share(*v as f64, n),
            "per_household": share(*v as f64, hh),
        })).collect::<Vec<_>>(),
        "by_body_and_fuel_type": by_body_fuel.iter().map(|(((_, b), (_, f)), v)| serde_json::json!({
            "body_type": b,
            "fuel_type": f,
            "vehicles": v,
        })).collect::<Vec<_>>(),
        "by_body_fuel_and_age": s.fleet,
        "vehicle_miles_by_fuel": {
            "measure": "Daily vehicle miles from the resident trip table before boundary adjustments. This measure uses each auto trip (drive alone, shared ride 2, shared ride 3 or more) at its free-flow car path distance, divided by its occupancy as the trip matrices divide it (1, 2, and 3.33), times the tour's participants, and given the fuel of the vehicle its tour uses (tours.selected_vehicle). The total equals totals.vehicle_miles_daily_from_trips. A tour using a vehicle from outside the household (non_hh_veh) has no known fuel, and neither does an auto trip on a tour whose own mode uses no vehicle.",
            "total": miles_total,
            "rows": miles.iter().map(|(k, m)| serde_json::json!({
                "fuel": k,
                "label": fuel_label(k),
                "vehicle_miles": m,
                "share": share(**m, miles_total),
                "vehicle_trips": s.vehicle_trips_by_fuel.get(*k).copied().unwrap_or(0.0),
            })).collect::<Vec<_>>(),
        },
        "regional_constants": regional,
        "batches": BATCH_NOTE,
    })
}

/// Adds the household fleet beside ACS B25044 to the reality check's
/// vehicles-available comparison of a run with household vehicles
/// ([`tm_check::vehicles::fleet_check`]). Without B25044 there is no such
/// comparison, and nothing is added; a fleet that cannot be compared is
/// said in a note.
pub fn note_check(
    rc: &mut tm_check::RealityCheck,
    model: &crate::check::ModelSide,
    observed: &crate::check::Observed,
    results: &std::path::Path,
) -> crate::Result<()> {
    let Some(b25044) = observed.acs.as_ref().ok().and_then(|a| a.table("B25044")) else {
        return Ok(());
    };
    let Some(c) = rc
        .comparisons
        .iter_mut()
        .find(|c| c.key == "vehicles_available")
    else {
        return Ok(());
    };
    let file = results.join("vehicles.csv");
    let rows = csv::Reader::from_path(&file)
        .map_err(|e| crate::RunError::io(&file, e))?
        .records()
        .try_fold(0usize, |n, row| row.map(|_| n + 1))
        .map_err(|e| crate::RunError::io(&file, e))?;
    match tm_check::vehicles::fleet_check(&model.run, &model.crosswalk, b25044, rows as f64) {
        Ok(f) => {
            c.tables.push(f.table);
            c.summary.extend(f.summary);
            c.notes.extend(f.notes);
        }
        Err(e) => c.notes.push(format!(
            "The household fleet was not compared with B25044: {e}."
        )),
    }
    Ok(())
}

#[cfg(test)]
mod tests;

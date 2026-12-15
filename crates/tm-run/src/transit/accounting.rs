//! Demand accounting before transit routing. Shares are the saved road
//! loading shares, not a new transit mode or boundary-access assumption.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_transit::Period;
use tm_transit::assign::{TransitTrip, path_for_trip_mode, period_of_hour};

use super::TripRow;
use crate::tables::{CsvOut, float};

pub const ACCOUNTING_FILE: &str = "transit_trip_accounting.csv";
const METHOD: &str = "Linked person-trip weights before routing: participants / household sample rate. Work and atwork retain 1 minus the saved LODES out_share of the household home zone, matching road loading. Other purposes retain all weight. Empty shares mean no external adjustment. No replacement transit trip to an outside workplace is invented. Removed weights are separate from retained trips that cannot be routed.";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TripAccounting {
    pub method: String,
    pub original_linked_trip_weight: f64,
    pub retained_linked_trip_weight: f64,
    pub removed_work_weight: f64,
    pub removed_atwork_weight: f64,
    /// Fixed key order; CSV includes origin and destination for auditing.
    #[serde(skip)]
    pub cells: Vec<AccountingCell>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AccountingKey {
    pub period: String,
    pub path: String,
    pub home_zone_id: i64,
    pub primary_purpose: String,
    pub origin: i64,
    pub destination: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountingCell {
    pub key: AccountingKey,
    pub out_share: f64,
    pub original_weight: f64,
    pub retained_weight: f64,
    pub removed_weight: f64,
}

impl TripAccounting {
    pub fn csv(&self, status: &str) -> Vec<u8> {
        let mut out = CsvOut::new(&[
            "period",
            "path",
            "home_zone_id",
            "primary_purpose",
            "origin",
            "destination",
            "out_share",
            "original_linked_trip_weight",
            "retained_linked_trip_weight",
            "removed_linked_trip_weight",
            "method",
            "model_status",
        ]);
        for c in &self.cells {
            out.row(&[
                c.key.period.clone(),
                c.key.path.clone(),
                c.key.home_zone_id.to_string(),
                c.key.primary_purpose.clone(),
                c.key.origin.to_string(),
                c.key.destination.to_string(),
                float(c.out_share),
                float(c.original_weight),
                float(c.retained_weight),
                float(c.removed_weight),
                self.method.clone(),
                status.into(),
            ]);
        }
        out.finish()
    }
}

/// Rows accumulate in input order; cells and routed demand emit in key
/// order. Zero retained cells stay in the accounting but never reach routing.
/// `out_share[k]` belongs to home zone `k + 1`, as in work_tour_removal.
pub fn accounted_transit_trips(
    rows: &[TripRow],
    sample_rate: &BTreeMap<i64, f64>,
    participants: &BTreeMap<i64, f64>,
    periods: &[Period],
    out_share: &[f64],
) -> Result<(Vec<TransitTrip>, TripAccounting), String> {
    for (k, &share) in out_share.iter().enumerate() {
        if !share.is_finite() || !(0.0..=1.0).contains(&share) {
            return Err(format!("home zone {} has invalid out_share {share}", k + 1));
        }
    }
    let mut routed: BTreeMap<(String, String, i64, i64), f64> = BTreeMap::new();
    let mut cells: BTreeMap<AccountingKey, AccountingCell> = BTreeMap::new();
    for r in rows {
        let Some(path) = path_for_trip_mode(&r.trip_mode, r.outbound) else {
            continue;
        };
        let rate = *sample_rate.get(&r.household_id).ok_or_else(|| {
            format!(
                "a trip names household {}, which has no row",
                r.household_id
            )
        })?;
        if !(rate > 0.0 && rate.is_finite()) {
            return Err(format!(
                "household {} has sample rate {rate}",
                r.household_id
            ));
        }
        // Preserve the existing transit participant rule.
        let people = participants.get(&r.tour_id).copied().unwrap_or(1.0);
        let original = people.max(1.0) / rate;
        if !people.is_finite() || !original.is_finite() {
            return Err(format!(
                "tour {} has non-finite expanded transit weight",
                r.tour_id
            ));
        }
        let share = if out_share.is_empty() {
            0.0
        } else {
            usize::try_from(r.home_zone_id.saturating_sub(1))
                .ok()
                .and_then(|k| out_share.get(k))
                .copied()
                .ok_or_else(|| {
                    format!(
                        "household {} has no outbound share for zone {}",
                        r.household_id, r.home_zone_id
                    )
                })?
        };
        let is_work = matches!(r.primary_purpose.as_str(), "work" | "atwork");
        let removed = if is_work { original * share } else { 0.0 };
        let retained = original - removed;
        let period =
            period_of_hour(periods, r.depart).unwrap_or_else(|| format!("hour {}", r.depart));
        let key = AccountingKey {
            period: period.clone(),
            path: path.clone(),
            home_zone_id: r.home_zone_id,
            primary_purpose: r.primary_purpose.clone(),
            origin: r.origin,
            destination: r.destination,
        };
        let cell = cells.entry(key.clone()).or_insert(AccountingCell {
            key,
            out_share: share,
            original_weight: 0.0,
            retained_weight: 0.0,
            removed_weight: 0.0,
        });
        cell.original_weight += original;
        cell.retained_weight += retained;
        cell.removed_weight += removed;
        if retained > 0.0 {
            *routed
                .entry((period, path, r.origin, r.destination))
                .or_default() += retained;
        }
    }
    let trips: Vec<TransitTrip> = routed
        .into_iter()
        .map(|((period, path, origin, destination), trips)| TransitTrip {
            origin,
            destination,
            period,
            path,
            trips,
        })
        .collect();
    let mut accounting = TripAccounting {
        method: METHOD.into(),
        cells: cells.into_values().collect(),
        ..Default::default()
    };
    for c in &accounting.cells {
        accounting.original_linked_trip_weight += c.original_weight;
        match c.key.primary_purpose.as_str() {
            "work" => accounting.removed_work_weight += c.removed_weight,
            "atwork" => accounting.removed_atwork_weight += c.removed_weight,
            _ => {}
        }
    }
    // Sum the actual routed inputs in the same order as TransitSummary.
    accounting.retained_linked_trip_weight = trips.iter().map(|t| t.trips).sum::<f64>() + 0.0;
    Ok((trips, accounting))
}

#[cfg(test)]
mod tests;

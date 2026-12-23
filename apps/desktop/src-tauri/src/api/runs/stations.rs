//! The model records a target and a paired volume for each station, in
//! crossings. A trip passing through the region appears at both ends.
//! Read the saved table so the same review works for earlier studies too.

use super::{parse_csv, read_json};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Serialize)]
pub(super) struct Pairing {
    target_ends: f64,
    paired_ends: f64,
    stations: Vec<Station>,
}

#[derive(Serialize)]
struct Station {
    id: u64,
    road: String,
    side: String,
    class: String,
    daily_volume: f64,
    target: f64,
    paired: f64,
}

// CSV rows and the summary add the same quantities in different orders.
// This is only a readback check. It does not govern assignment or fit.
fn agrees(a: f64, b: f64) -> bool {
    a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-12 * a.max(b).max(1.)
}

fn exceeds(value: f64, limit: f64) -> bool {
    value > limit && !agrees(value, limit)
}

/// A missing table must never look like zero through traffic. Withhold the
/// review if the file, coverage or units cannot be reconciled.
pub(super) fn pairing(dir: &Path, integrity: &Value, summary: &Value) -> Option<Pairing> {
    let result = integrity["results_sha256"].as_str()?;
    let external = &summary["external_and_trucks"];
    let n = external["stations"].as_u64()?;
    let trips = external["through_vehicle_trips"].as_f64()?;
    if n == 0 || trips < 0. || integrity["verified"] != true {
        return None;
    }
    let name = "results/external_stations.csv";
    let manifest = read_json(&dir.join("manifest.json")).ok()?;
    if manifest["results_sha256"] != result {
        return None;
    }
    let file = manifest["files"]
        .as_array()?
        .iter()
        .find(|r| r["path"] == name)?;
    let text = std::fs::read_to_string(dir.join(name)).ok()?;
    if file["sha256"] != tm_data::sha256::sha256_hex(text.as_bytes()) {
        return None;
    }
    let rows = parse_csv(&text);
    let (header, body) = rows.split_first()?;
    if n != body.len() as u64 || header.iter().collect::<BTreeSet<_>>().len() != header.len() {
        return None;
    }
    let index = |name: &str| header.iter().position(|h| h == name);
    let id = index("station_id")?;
    let road = index("road")?;
    let side = index("side")?;
    let class = index("class")?;
    let volume = index("daily_volume")?;
    let target = index("through_target")?;
    let assigned = index("through_assigned")?;
    let mut seen = BTreeSet::new();
    let mut stations = Vec::new();
    let mut target_ends = 0.;
    let mut paired_ends = 0.;
    let mut total = 0.;
    for row in body {
        if row.len() != header.len() {
            return None;
        }
        let id = row[id].parse::<u64>().ok()?;
        let number = |i: usize| {
            row[i]
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.)
        };
        let target = number(target)?;
        let paired = number(assigned)?;
        let daily_volume = number(volume)?;
        // A through trip cannot both enter and leave at the same station.
        if id == 0
            || !seen.insert(id)
            || exceeds(target, daily_volume)
            || exceeds(paired, target)
            || exceeds(paired, trips)
        {
            return None;
        }
        stations.push(Station {
            id,
            road: row[road].clone(),
            side: row[side].clone(),
            class: row[class].clone(),
            daily_volume,
            target,
            paired,
        });
        target_ends += target;
        paired_ends += paired;
        total += daily_volume;
    }
    if !target_ends.is_finite()
        || !agrees(total, external["station_daily_volume"].as_f64()?)
        || !agrees(paired_ends, 2. * trips)
    {
        return None;
    }
    // Among fully paired stations, show the largest partners before roads
    // with no through target. Ignore negative roundoff in the display order.
    let gap = |s: &Station| (s.target - s.paired).max(0.);
    stations.sort_by(|a, b| {
        gap(b)
            .total_cmp(&gap(a))
            .then(b.target.total_cmp(&a.target))
            .then(a.id.cmp(&b.id))
    });
    Some(Pairing {
        target_ends,
        paired_ends,
        stations,
    })
}

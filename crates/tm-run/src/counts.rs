//! Manual, directional comparisons against a finished study. Nothing here
//! edits demand, loads counts into assignment, or selects parameters.

mod input;
mod map;
mod metrics;
#[cfg(test)]
mod tests;

pub use input::{Count, Direction, HEADER, MAX_BYTES, MAX_ROWS, Plan, Role, prepare, read_file};
pub use map::geojson;
pub use metrics::{Basis, Screenline, Summary};

use crate::{Result, RunError, context::read_json, outputs::verify_manifest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub csv_sha256: String,
    pub results_sha256: String,
    pub original_manifest_sha256: String,
    pub network_sha256: String,
    pub road_map_sha256: String,
    pub road_edits_up_to: Option<String>,
    pub model_status: String,
    pub model_build: String,
    pub comparison_build: &'static str,
    pub region: Value,
    pub seed: String,
    pub convergence: Convergence,
    pub adjusted: bool,
    pub submitted: usize,
    pub matched: usize,
    pub summaries: Vec<Summary>,
    pub screenlines: Vec<Screenline>,
    pub rows: Vec<Row>,
    pub notes: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Convergence {
    pub assignment: Option<bool>,
    pub feedback: Option<bool>,
    pub converged: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct Row {
    #[serde(flatten)]
    pub count: Count,
    pub road_name: Option<String>,
    pub road_ref: Option<String>,
    pub road_class: Option<String>,
    pub assignable: Option<bool>,
    pub boundary_station: Option<i64>,
    pub boundary_source: Option<String>,
    pub shared_boundary_ways: Vec<i64>,
    pub modeled: Option<f64>,
    pub difference: Option<f64>,
    pub percent_difference: Option<f64>,
    pub excluded: Option<&'static str>,
}

#[derive(Debug, Deserialize)]
struct Road {
    link_id: i64,
    a_node: i64,
    b_node: i64,
    two_way: bool,
    name: String,
    #[serde(rename = "ref")]
    road_ref: String,
    class: String,
    inside_region: bool,
    #[serde(default)]
    assignable: Option<bool>,
    #[serde(skip)]
    ways: Vec<i64>,
    daily_ab: f64,
    daily_ba: Option<f64>,
    daily_total: f64,
}

#[derive(Deserialize)]
struct Station {
    station_id: i64,
    crossing_links: String,
    volume_source: String,
}

fn usage(s: impl Into<String>) -> RunError {
    RunError::Usage(s.into())
}

fn read_roads(path: &Path, requested: &BTreeSet<i64>) -> Result<BTreeMap<i64, Road>> {
    // Stream even a large network. Retain only readings for the requested links.
    let mut csv = csv::Reader::from_path(path).map_err(|e| RunError::io(path, e))?;
    let mut roads = BTreeMap::new();
    for road in csv.deserialize::<Road>() {
        let road = road.map_err(|e| RunError::io(path, e))?;
        let id = road.link_id;
        if !requested.contains(&id) {
            continue;
        }
        if road.assignable == Some(false) && road.daily_total > 0.0 {
            return Err(usage(format!(
                "Link {id} carries traffic but the saved road table marks it outside the assignment network. Keep the original study and run a new baseline with the corrected engine."
            )));
        }
        if road.two_way != road.daily_ba.is_some()
            || [
                road.daily_ab,
                road.daily_ba.unwrap_or_default(),
                road.daily_total,
            ]
            .into_iter()
            .any(|x| !x.is_finite() || x < 0.0)
            || road.daily_ab + road.daily_ba.unwrap_or_default() != road.daily_total
            || road.class.is_empty()
        {
            return Err(usage(format!(
                "The saved road table has inconsistent daily volumes or class for link {id}."
            )));
        }
        if roads.insert(id, road).is_some() {
            return Err(usage(format!(
                "The road table lists link {id} more than once."
            )));
        }
    }
    Ok(roads)
}

/// Locally numbered links and nodes can coincide in unrelated runs.
/// Also require one planner-confirmed physical OSM way for the site.
fn attach_ways(
    path: &Path,
    roads: &mut BTreeMap<i64, Road>,
    crossings: &BTreeMap<i64, (i64, String)>,
) -> Result<BTreeSet<i64>> {
    #[derive(Deserialize)]
    struct Link {
        link_id: i64,
        a_node: i64,
        b_node: i64,
        osm_way_ids: String,
    }
    let mut reader = csv::Reader::from_path(path).map_err(|e| RunError::io(path, e))?;
    let mut station_ways = BTreeSet::new();
    for link in reader.deserialize::<Link>() {
        let link = link.map_err(|e| RunError::io(path, e))?;
        let way_ids = || {
            link.osm_way_ids.split(';').map(|way| {
                way.trim()
                    .parse::<i64>()
                    .map_err(|_| usage("Invalid OSM way ID in the saved network."))
            })
        };
        if crossings.contains_key(&link.link_id) {
            for id in way_ids() {
                station_ways.insert(id?);
            }
        }
        let Some(road) = roads.get_mut(&link.link_id) else {
            continue;
        };
        if (road.a_node, road.b_node) != (link.a_node, link.b_node) || !road.ways.is_empty() {
            return Err(usage(format!(
                "The input network disagrees with the saved link {}.",
                link.link_id
            )));
        }
        for id in way_ids() {
            road.ways.push(id?);
        }
    }
    Ok(station_ways)
}

/// A modeled link can combine several OSM ways. Two sites can name
/// different ways and still share a third one in the actual network.
fn check_way_roles(rows: &[Count], roads: &BTreeMap<i64, Road>) -> Result<()> {
    let mut roles = BTreeMap::new();
    for c in rows {
        let Some(road) = roads.get(&c.link_id) else {
            continue;
        };
        if (road.a_node, road.b_node) != (c.a_node, c.b_node) || !road.ways.contains(&c.osm_way_id)
        {
            continue; // This record will be excluded for a location mismatch.
        }
        for &way in &road.ways {
            if roles.insert(way, c.role).is_some_and(|role| role != c.role) {
                return Err(usage(format!(
                    "Calibration and holdout links share OpenStreetMap way {way}. Keep the whole corridor in one role and review the file again."
                )));
            }
        }
    }
    Ok(())
}

fn read_stations(path: &Path, expected: Option<u64>) -> Result<BTreeMap<i64, (i64, String)>> {
    let mut crossings = BTreeMap::new();
    if !path.try_exists().map_err(|e| RunError::io(path, e))? && expected == Some(0) {
        return Ok(crossings);
    }
    let mut csv = csv::Reader::from_path(path).map_err(|e| RunError::io(path, e))?;
    let mut found = 0;
    for station in csv.deserialize::<Station>() {
        let s = station.map_err(|e| RunError::io(path, e))?;
        found += 1;
        for id in s.crossing_links.split_whitespace() {
            let link = id
                .parse::<i64>()
                .map_err(|_| usage("A boundary station has an invalid link ID."))?;
            crossings
                .entry(link)
                .or_insert_with(|| (s.station_id, s.volume_source.clone()));
        }
    }
    if expected.is_some_and(|n| n != found) {
        return Err(usage(
            "The number of boundary stations differs from the summary.",
        ));
    }
    Ok(crossings)
}

const UNASSIGNABLE: &str = "Outside the connected assignment network. The model can assign no trips here. This count is excluded from error statistics.";

fn match_count(
    c: Count,
    roads: &BTreeMap<i64, Road>,
    crossings: &BTreeMap<i64, (i64, String)>,
    station_ways: &BTreeSet<i64>,
) -> Row {
    let road = roads.get(&c.link_id);
    let station = crossings.get(&c.link_id);
    let value = match road {
        None => Err("Link ID absent from this network."),
        Some(r) if (r.a_node, r.b_node) != (c.a_node, c.b_node) => {
            Err("Ordered endpoints differ. Check the network and direction.")
        }
        Some(r) if !r.ways.contains(&c.osm_way_id) => {
            Err("OSM way differs from the saved network.")
        }
        Some(r) if !r.inside_region => {
            Err("Outside the region. The network buffer is for routing.")
        }
        Some(_) if station.is_some() && c.role == Role::Holdout => {
            Err("Boundary station link. Its volume may have informed the model.")
        }
        Some(r) => match c.direction {
            Direction::AB => Ok(r.daily_ab),
            Direction::BA => r.daily_ba.ok_or("No B to A movement on this one-way link."),
            Direction::Total if !r.two_way => {
                Err("A two-way total needs a two-way link. Use AB for a one-way count.")
            }
            Direction::Total => Ok(r.daily_total),
        },
    };
    // Count a confirmed assignment exclusion only after checking the
    // location, study area, role and requested direction.
    let value = match (value, road) {
        (Ok(_), Some(r)) if r.assignable == Some(false) => Err(UNASSIGNABLE),
        (other, _) => other,
    };
    let obs = f64::from(c.weekday_vehicles);
    let modeled = value.ok();
    let difference = modeled.map(|m| m - obs);
    Row {
        count: c,
        road_name: road.map(|r| r.name.clone()),
        road_ref: road.map(|r| r.road_ref.clone()),
        road_class: road.map(|r| r.class.clone()),
        assignable: road.and_then(|r| r.assignable),
        boundary_station: station.map(|s| s.0),
        boundary_source: station.map(|s| s.1.clone()),
        shared_boundary_ways: road
            .into_iter()
            .flat_map(|r| r.ways.iter().copied())
            .filter(|way| station_ways.contains(way))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        modeled,
        difference,
        percent_difference: difference.filter(|_| obs > 0.0).map(|e| 100.0 * e / obs),
        excluded: value.err(),
    }
}

/// The expected CSV digest comes from the pre-comparison role review. The
/// desktop also supplies the signature shown when the study was opened.
pub fn compare(
    root: &Path,
    input: &[u8],
    expected_csv: &str,
    expected_results: Option<&str>,
) -> Result<Report> {
    let plan = prepare(input)?;
    if plan.csv_sha256 != expected_csv {
        return Err(usage(
            "The count file or roles changed. Review the new file before comparing.",
        ));
    }
    let (verified, manifest, original) = verify_manifest(root, false)?;
    if expected_results.is_some_and(|x| x != verified.results_sha256) {
        return Err(usage(
            "The study changed since it was opened. Reopen the study and review its links.",
        ));
    }
    let summary: Value = read_json(&root.join("summary.json"))?;
    let run: Value = read_json(&root.join("run.json"))?;
    let seed = run["seed"]
        .as_u64()
        .ok_or_else(|| usage("Missing model seed."))?;
    let build = run["build"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| usage("Missing model build."))?;
    let requested = plan.rows.iter().map(|c| c.link_id).collect();
    let network = "inputs/network_links.csv";
    let file_sha = |name: &str| {
        manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["path"] == name)
            .and_then(|entry| entry["sha256"].as_str())
            .ok_or_else(|| usage(format!("This study lacks a verified {name} file.")))
    };
    let network_sha256 = file_sha(network)?;
    let road_map_sha256 = file_sha("results/link_volumes.geojson")?;
    let mut roads = read_roads(&root.join("results/link_volumes.csv"), &requested)?;
    let external = &summary["external_and_trucks"];
    let expected = if external.is_null() {
        Some(0)
    } else {
        external["stations"].as_u64()
    };
    let crossings = read_stations(&root.join("results/external_stations.csv"), expected)?;
    let station_ways = attach_ways(&root.join(network), &mut roads, &crossings)?;
    check_way_roles(&plan.rows, &roads)?;
    let rows: Vec<_> = plan
        .rows
        .into_iter()
        .map(|c| match_count(c, &roads, &crossings, &station_ways))
        .collect();
    let (summaries, screenlines) = metrics::summarize(&rows);
    if original != verify_manifest(root, false)?.2 {
        return Err(usage(
            "The study changed during comparison. Reopen the study.",
        ));
    }
    let convergence = &summary["convergence"];
    Ok(Report {
        schema: "travel-model.weekday-counts.v1",
        csv_sha256: plan.csv_sha256,
        results_sha256: verified.results_sha256,
        original_manifest_sha256: original,
        network_sha256: network_sha256.into(),
        road_map_sha256: road_map_sha256.into(),
        road_edits_up_to: run["data"]["openstreetmap"]["edits_up_to"]
            .as_str()
            .map(str::to_owned),
        model_status: run["model_status"]
            .as_str()
            .ok_or_else(|| usage("Missing model status."))?
            .to_owned(),
        model_build: build.to_owned(),
        comparison_build: crate::BUILD_ID,
        region: summary["region"].clone(),
        seed: seed.to_string(),
        convergence: Convergence {
            assignment: convergence["assignment_converged"].as_bool(),
            feedback: convergence["feedback_stable"].as_bool(),
            converged: convergence["converged"].as_bool(),
        },
        adjusted: !summary["constant_adjustment"].is_null(),
        submitted: rows.len(),
        matched: rows.iter().filter(|r| r.modeled.is_some()).count(),
        summaries,
        screenlines,
        rows,
        notes: vec![
            "Daily vehicles. Signed differences are model minus observed. The denominator for percent RMSE is mean observed volume. Zero denominators are unavailable. Excluded rows do not enter the statistics.",
            "Each record has equal weight. The two directions at a site are related observations. Keep these measures separate from two-way link totals.",
            "Review excluded roads before using the error statistics. Counts on identified roads that cannot carry modeled trips are omitted. The reported errors can understate problems with the network.",
            "If assignable is unknown, this older study cannot distinguish an unused road from a road outside the assignment network. Review zeros before drawing conclusions.",
            "Roles come from the supplied file. This comparison fits no parameters and cannot verify independence. Do not tune on holdouts. Check shared sources, nearby roads, group definitions and prior use.",
            "A holdout on a boundary station link is excluded. Other links sharing an OpenStreetMap way with a station are flagged for review. Shared geometry alone cannot establish whether the same observation was used.",
            "The model represents a weekday. Some external flows use annual average traffic. Check dates, closures, holidays and seasonality.",
            "Screenlines total the listed movements only. A missing match suppresses both totals. Check geographic completeness and avoid counting the same trip twice.",
            "Review convergence and coverage before interpreting differences. No statistic is a universal pass threshold.",
        ],
    })
}

//! The planner supplies confirmed links, observation roles and the sampling
//! unit. A regional result file is never consulted during this step.

use crate::{Result, RunError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

pub const HEADER: &str = "site,source,date,hours,group,screenline,role,osm_way_id,link_id,a_node,b_node,direction,weekday_vehicles";
pub const MAX_BYTES: usize = 384 * 1024;
pub const MAX_ROWS: usize = 2000;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Calibration,
    Holdout,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    AB,
    BA,
    #[serde(rename = "total")]
    Total,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Count {
    pub site: String,
    pub source: String,
    pub date: String,
    pub hours: u8,
    pub group: String,
    pub screenline: String,
    pub role: Role,
    pub osm_way_id: i64,
    pub link_id: i64,
    pub a_node: i64,
    pub b_node: i64,
    pub direction: Direction,
    pub weekday_vehicles: u32,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub csv_sha256: String,
    pub calibration: usize,
    pub holdout: usize,
    pub rows: Vec<Count>,
}

fn usage(s: impl Into<String>) -> RunError {
    RunError::Usage(s.into())
}

pub fn read_file(path: &Path) -> Result<Vec<u8>> {
    let f = std::fs::File::open(path).map_err(|e| RunError::io(path, e))?;
    let mut buffer = Vec::new();
    f.take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut buffer)
        .map_err(|e| RunError::io(path, e))?;
    Ok(buffer)
}

fn weekday(value: &str) -> bool {
    if value.len() != 10
        || !value.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let Some(seconds) = tm_data::utc::parse_rfc3339(&format!("{value}T00:00:00Z")) else {
        return false;
    };
    // Epoch day zero was a Thursday.
    seconds >= 0
        && (seconds / 86400 + 3).rem_euclid(7) < 5
        && value <= &tm_data::utc::now_rfc3339()[..10]
}

fn key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn check_row(c: &Count) -> std::result::Result<(), &'static str> {
    if [&c.site, &c.source, &c.group].iter().any(|s| s.is_empty()) {
        return Err("Supply a site, a source and a group for every observation.");
    }
    for label in [&c.site, &c.source, &c.group, &c.screenline] {
        if label.chars().count() > 120 || label.chars().any(char::is_control) {
            return Err("Use single-line labels of at most 120 characters.");
        }
    }
    if !weekday(&c.date) || c.hours != 24 {
        return Err(
            "Supply a full 24-hour count for a weekday from 1970 through today, in YYYY-MM-DD format.",
        );
    }
    // Preserve integer identities exactly in both the CLI and JavaScript.
    if [c.link_id, c.osm_way_id, c.a_node, c.b_node]
        .into_iter()
        .any(|id| !(1..=9_007_199_254_740_991).contains(&id))
        || c.a_node == c.b_node
    {
        return Err(
            "Supply positive OSM way, link and node IDs and two distinct endpoints from the road table.",
        );
    }
    Ok(())
}

fn parse(input: &[u8]) -> Result<Vec<Count>> {
    if input.len() > MAX_BYTES {
        return Err(usage(
            "The count file exceeds 384 KiB. Keep complete groups together when splitting a study.",
        ));
    }
    std::str::from_utf8(input).map_err(|_| usage("Save the count file in UTF-8."))?;
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(input);
    if !reader
        .headers()
        .map_err(|_| usage("Cannot read the CSV header."))?
        .iter()
        .eq(HEADER.split(','))
    {
        return Err(usage(format!(
            "Use this count header in this order. {HEADER}"
        )));
    }
    let mut rows: Vec<Count> = Vec::new();
    let mut sites = BTreeMap::new();
    let mut groups = BTreeMap::new();
    let mut ways = BTreeMap::new();
    let mut screens = BTreeMap::new();
    let mut links = BTreeMap::<i64, Vec<usize>>::new();
    for row in reader.deserialize::<Count>() {
        let number = rows.len() + 2;
        let invalid = |cause: &str| usage(format!("CSV record {number}. {cause}"));
        let c = row.map_err(|_| invalid(
            "Check columns, whole vehicle counts, IDs, role (calibration or holdout) and direction (AB, BA or total)."
        ))?;
        if rows.len() >= MAX_ROWS {
            return Err(usage(format!(
                "The count file exceeds {MAX_ROWS} observations."
            )));
        }
        check_row(&c).map_err(invalid)?;
        if rows.first().is_some_and(|r| r.date[..4] != c.date[..4]) {
            return Err(invalid("Use one observation year per file."));
        }
        // Keep paired directions and related sites on the same side of a split.
        if ways
            .insert(c.osm_way_id, c.role)
            .is_some_and(|role| role != c.role)
        {
            return Err(invalid(
                "One OpenStreetMap way cannot supply both calibration and holdout observations.",
            ));
        }
        if groups
            .insert(key(&c.group), c.role)
            .is_some_and(|role| role != c.role)
        {
            return Err(invalid("A group cannot mix calibration and holdout sites."));
        }
        if sites
            .insert(key(&c.site), c.link_id)
            .is_some_and(|link| link != c.link_id)
        {
            return Err(invalid(
                "A site must refer to one road link. Give separate carriageways distinct site IDs in the same group.",
            ));
        }
        if !c.screenline.is_empty() {
            let spec = (key(&c.group), c.date.clone(), c.role, c.screenline.clone());
            if screens
                .insert(key(&c.screenline), spec.clone())
                .is_some_and(|s| s != spec)
            {
                return Err(invalid(
                    "Use identical spelling, group, date and role throughout each screenline.",
                ));
            }
        }
        let siblings = links.entry(c.link_id).or_default();
        for &index in siblings.iter() {
            let prior = &rows[index];
            if c.direction == prior.direction
                || c.direction == Direction::Total
                || prior.direction == Direction::Total
            {
                return Err(invalid(
                    "A link can have one total or one observation per direction. Remove duplicates and overlapping totals.",
                ));
            }
            if c.role != prior.role
                || c.osm_way_id != prior.osm_way_id
                || c.site != prior.site
                || c.group != prior.group
                || c.source != prior.source
                || c.date != prior.date
                || c.a_node != prior.a_node
                || c.b_node != prior.b_node
            {
                return Err(invalid(
                    "Both directions of a link need the same site, OSM way, group, role, source, date and ordered endpoints.",
                ));
            }
        }
        siblings.push(rows.len());
        rows.push(c);
    }
    if rows.is_empty() {
        return Err(usage(
            "Add at least one full weekday observation below the header.",
        ));
    }
    Ok(rows)
}

/// Attest the submitted bytes, including role assignments, before displaying
/// model values. This does not independently establish when a role was chosen.
pub fn prepare(input: &[u8]) -> Result<Plan> {
    let rows = parse(input)?;
    let calibration = rows.iter().filter(|r| r.role == Role::Calibration).count();
    Ok(Plan {
        csv_sha256: tm_data::sha256::sha256_hex(input),
        calibration,
        holdout: rows.len() - calibration,
        rows,
    })
}

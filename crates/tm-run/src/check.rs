//! The reality check as a step of every run: the model beside public
//! observed data (`tm-check`), written to `reality_check.json` at the top of
//! the run folder, with a one-line-per-comparison digest in `summary.json`.
//!
//! The step runs inside the last stage, after the feedback loop, so a
//! planner gets the check without a second command. [`recompute`] does the
//! same for a finished run folder without running the model again
//! (`travel-model check`).
//!
//! # What the run supplies ([`ModelSide`])
//!
//! | Input | Where it comes from |
//! |---|---|
//! | Final tables | `results/households.csv`, `persons.csv`, `tours.csv`, `trips.csv`, as the feedback loop wrote them |
//! | Zone to block group, and a point for each block group | the zone system (`tm-zones`): each zone's GEOID and centroid, with the TIGER/Line year of its boundaries |
//! | Whether a link can carry assigned traffic | `core` on each car link of the network (`tm-roadnet`), through `tm_check::traffic::links_from_roadnet` |
//! | Daily link volumes | the loop's averaged volumes, summed over the five periods and all vehicle classes, in the order `results/link_volumes.csv` sums them |
//! | Congested AM drive time and distance | the AM car skim at the link times of those averaged volumes: the skims the loop holds when it ends |
//! | What the volumes stand for | the periods assigned, the clock hours the pack's trip-matrix settings give each (`write_trip_matrices.yaml`, `CONSTANTS.time_periods`), and the loop's record of which iterations are in the average |
//!
//! # Observed data ([`Observed`])
//!
//! Four gather steps of the fetch stage download it ([`CHECK_STEPS`]), and
//! the check reads it from the cache, never from the network. A dataset the
//! cache lacks does not stop anything: each comparison that needs it is
//! listed under `not_run` with the reason, and a notice says so.
//!
//! # Why the check is outside the results hash
//!
//! `results_sha256` promises that the same data and seed give the same
//! model inputs and results (it leaves the build identity out, so a code
//! change that leaves results alone leaves the hash alone). The check also depends on observed data that no
//! model input reads, that its publisher can revise, and that may not be
//! reachable on the day of a run. [`recompute`] preserves that original check. So `reality_check.json` is listed in the manifest with its
//! own checksum and left out of the hash, and the hash covers `summary.json`
//! with its `reality_check` entry removed ([`summary_without_digest`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tm_check::check::{AcsInputs, LodesInputs, NotRun, PointInputs, TrafficInputs};
use tm_check::flows::Districts;
use tm_check::model::{ModelRun, ZoneCrosswalk, ZoneMatrix};
use tm_check::report::{Cell, Comparison, SourceNote, thousands};
use tm_check::traffic::{MatchOptions, ModelLink, VolumeBasis, links_from_roadnet};
use tm_check::{RealityCheck, RealityCheckInputs, reality_check};
use tm_core::table::{Column, Table};
use tm_data::acs::{AcsData, AcsOptions};
use tm_data::hpms::HpmsRegion;
use tm_data::lodes::{JobType, LodesOptions, LodesRegion};
use tm_data::lodes_external::LodesOutbound;
use tm_data::ntd::NtdRegion;
use tm_data::region::LonLat;
use tm_data::{DataError, DataSession, NetworkMode, Region, SessionOptions, YearChoice};
use tm_roadnet::{CarSkims, RoadNetwork};
use tm_zones::ZoneSystem;

use crate::assign::PeriodVolumes;
use crate::context::{RunContext, read_json, write_file, write_json};
use crate::notice::RunNotice;
use crate::outputs::member_key;
use crate::regionbuild::RegionState;
use crate::skims::PERIODS;
use crate::{Result, RunError, Stage};

mod refresh;
pub(crate) use refresh::observation_inputs;

/// The file at the top of a run folder that the app's results screen reads.
pub const CHECK_FILE: &str = "reality_check.json";

/// The entry of `summary.json` that holds the digest.
pub const SUMMARY_KEY: &str = "reality_check";

/// Sources the check can refresh. Only NTD serves the comparison alone.
/// The other three affect model inputs when available.
pub const CHECK_STEPS: [&str; 4] = ["acs-tracts-check", "lodes-outbound", "hpms", "ntd"];

/// The period whose congested drive time the commute comparison reads.
pub const COMMUTE_PERIOD: &str = "AM";

/// Said beside the traffic comparison wherever its numbers appear.
pub const VOLUMES_RUN_LOW: &str = "Model volumes will run low until trucks, visitors, and through trips are modeled: the model has residents' travel only, while the counts include every vehicle.";

/// What the digest is, for a reader of `summary.json`.
const DIGEST_ABOUT: &str = "The model beside public observed data, one line for each comparison: the headline model value, the observed value, and the difference (model minus observed). reality_check.json holds every table, note, source, and published guideline range. Nothing here is a judgment of the model: the guidelines were written for models calibrated to local data, which this model is not. Observed data can be revised by its publisher, so this entry and reality_check.json are left out of results_sha256.";

type Loaded<T> = std::result::Result<T, String>;

// ---------------------------------------------------------------------------
// The model side
// ---------------------------------------------------------------------------

/// What a run holds when its feedback loop has ended, as the check reads it.
pub struct ModelParts<'a> {
    pub zones: &'a ZoneSystem,
    pub network: &'a RoadNetwork,
    /// The loop's averaged volumes, one entry for each assigned period.
    pub volumes: &'a [PeriodVolumes],
    /// Labels of those periods, in the same order.
    pub periods: Vec<String>,
    /// The car skim of [`COMMUTE_PERIOD`] at the congested link times of
    /// `volumes`.
    pub am: &'a CarSkims,
    /// Share of households each feedback iteration simulated, in order.
    pub sample_shares: Vec<f64>,
    /// How many iterations, counted back from the last, are in `volumes`.
    pub iterations_averaged: usize,
    /// Clock hours (0 to 23) of each period the trip matrices are written
    /// for ([`trip_matrix_periods`]), or why they could not be read.
    pub period_hours: Loaded<Vec<(String, Vec<u32>)>>,
    /// The run's `results/` folder.
    pub results: &'a Path,
    /// Car links outside the core network that external stations made
    /// usable (sorted); they carry assigned traffic and are compared.
    pub usable_edge_links: &'a [i64],
    /// What the volumes include, when the run modeled external and truck
    /// travel.
    pub coverage: Option<tm_check::TrafficCoverage>,
}

/// Everything the check reads from the run.
#[derive(Clone, Debug)]
pub struct ModelSide {
    pub run: ModelRun,
    pub crosswalk: ZoneCrosswalk,
    /// One point for each block group that is a zone: the zone's centroid.
    pub points: BTreeMap<String, LonLat>,
    pub points_source: SourceNote,
    pub matrix: ZoneMatrix,
    pub links: Vec<ModelLink>,
    /// Labels from the same road network as the checked volumes, keyed by physical link ID.
    pub road_labels: BTreeMap<i64, String>,
    /// What the daily volumes stand for, or why that could not be
    /// established (the traffic comparison is then not made).
    pub basis: Loaded<VolumeBasis>,
    /// What the volumes include beyond residents' travel.
    pub coverage: Option<tm_check::TrafficCoverage>,
    /// Boardings from the run's transit assignment
    /// (`results/transit_routes.csv`), when the run made one.
    pub transit_boardings: Option<tm_check::transit::ModelBoardings>,
}

#[derive(Clone, Copy)]
enum Kind {
    Int,
    Float,
    Text,
}

/// Reads the named columns of a results table. The first column is the
/// index. A column marked optional is left out when the file has none. A
/// whole-number column with empty cells is read as floats with NaN there.
fn read_table(path: &Path, name: &str, cols: &[(&str, Kind, bool)]) -> Loaded<Table> {
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut r = csv::Reader::from_path(path).map_err(|e| at(&e))?;
    let head = r.headers().map_err(|e| at(&e))?.clone();
    let mut used: Vec<(&str, Kind, usize)> = Vec::new();
    for (k, (c, kind, optional)) in cols.iter().enumerate() {
        match head.iter().position(|h| h == *c) {
            Some(p) => used.push((c, *kind, p)),
            None if *optional && k > 0 => {}
            None => return Err(at(&format!("the table has no column {c}"))),
        }
    }
    let mut ints: Vec<Vec<Option<i64>>> = vec![Vec::new(); used.len()];
    let mut floats: Vec<Vec<f64>> = vec![Vec::new(); used.len()];
    let mut texts: Vec<Vec<Option<String>>> = vec![Vec::new(); used.len()];
    for (n, rec) in r.records().enumerate() {
        let rec = rec.map_err(|e| at(&e))?;
        for (k, (c, kind, p)) in used.iter().enumerate() {
            let v = rec.get(*p).unwrap_or("");
            let bad = |what: &str| at(&format!("row {}: {c} is {v:?}, not {what}", n + 2));
            match kind {
                Kind::Int if v.is_empty() => ints[k].push(None),
                Kind::Int => ints[k].push(Some(v.parse().map_err(|_| bad("a whole number"))?)),
                Kind::Float if v.is_empty() => floats[k].push(f64::NAN),
                Kind::Float => floats[k].push(v.parse().map_err(|_| bad("a number"))?),
                Kind::Text => texts[k].push((!v.is_empty()).then(|| v.to_string())),
            }
        }
    }
    let index: Vec<i64> = std::mem::take(&mut ints[0])
        .into_iter()
        .collect::<Option<_>>()
        .ok_or_else(|| at(&format!("{} has an empty cell", used[0].0)))?;
    let mut t = Table::new(name, used[0].0, index);
    for (k, (c, kind, _)) in used.iter().enumerate().skip(1) {
        let col = match kind {
            Kind::Int => {
                let v = std::mem::take(&mut ints[k]);
                if v.iter().all(Option::is_some) {
                    Column::I64(v.into_iter().flatten().collect())
                } else {
                    Column::F64(
                        v.into_iter()
                            .map(|x| x.map_or(f64::NAN, |i| i as f64))
                            .collect(),
                    )
                }
            }
            Kind::Float => Column::F64(std::mem::take(&mut floats[k])),
            Kind::Text => Column::Str(std::mem::take(&mut texts[k])),
        };
        t.set(c, col).map_err(|e| at(&e))?;
    }
    Ok(t)
}

/// The final tables of a run folder, with the columns the check reads
/// (`tm_check::check`, "What the caller supplies").
pub fn read_results(results: &Path) -> Loaded<ModelRun> {
    use Kind::*;
    Ok(ModelRun {
        households: read_table(
            &results.join("households.csv"),
            "households",
            &[
                ("household_id", Int, false),
                ("home_zone_id", Int, false),
                ("auto_ownership", Int, false),
                ("HHT", Int, true),
                ("gqtype", Int, true),
                ("sample_rate", Float, true),
            ],
        )?,
        persons: read_table(
            &results.join("persons.csv"),
            "persons",
            &[
                ("person_id", Int, false),
                ("household_id", Int, false),
                ("home_zone_id", Int, false),
                ("workplace_zone_id", Int, false),
                ("is_worker", Text, true),
                ("work_from_home", Text, true),
            ],
        )?,
        tours: read_table(
            &results.join("tours.csv"),
            "tours",
            &[
                ("tour_id", Int, false),
                ("person_id", Int, false),
                ("household_id", Int, false),
                ("primary_purpose", Text, false),
                ("tour_mode", Text, false),
                ("origin", Int, false),
                ("destination", Int, false),
                ("tour_category", Text, true),
                ("tour_type_num", Int, true),
                ("number_of_participants", Int, true),
            ],
        )?,
        trips: read_table(
            &results.join("trips.csv"),
            "trips",
            &[
                ("trip_id", Int, false),
                ("household_id", Int, false),
                ("trip_mode", Text, false),
                ("tour_id", Int, true),
            ],
        )?,
    })
}

/// Use trips on the same paths as the boardings. A raw demand table may
/// still contain replaced commutes or trips that could not be routed.
fn read_linked_trips(results: &Path) -> Loaded<Option<BTreeMap<String, f64>>> {
    #[derive(Deserialize)]
    struct TripPath {
        path: String,
        loaded: bool,
        linked_trips: f64,
    }
    let path = results.join("transit_paths.csv");
    if !path.is_file() {
        if results.join(crate::transit::ACCOUNTING_FILE).is_file() {
            return Err(format!(
                "{} is missing for a run with transit trip accounting",
                path.display()
            ));
        }
        return Ok(None);
    }
    let mut reader =
        csv::Reader::from_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut sums = BTreeMap::new();
    for row in reader.deserialize::<TripPath>() {
        let row = row.map_err(|e| format!("{}: {e}", path.display()))?;
        if !row.linked_trips.is_finite()
            || row.linked_trips < 0.0
            || (!row.loaded && row.linked_trips != 0.0)
        {
            return Err(format!(
                "{} has invalid linked trips on {}",
                path.display(),
                row.path
            ));
        }
        if row.loaded {
            let class = row
                .path
                .split('_')
                .nth(1)
                .filter(|s| tm_check::transit::CLASSES.iter().any(|(k, _)| k == s))
                .ok_or_else(|| {
                    format!("{} has unknown transit path {}", path.display(), row.path)
                })?;
            *sums.entry(class.to_string()).or_default() += row.linked_trips;
        }
    }
    Ok(Some(sums))
}

/// Model boardings by GTFS feed, agency, and class over the day: the `DAY`
/// rows of `results/transit_routes.csv`. `Ok(None)` when the file is absent
/// (a run with no transit feed, or one written before the assignment).
pub fn read_transit_boardings(results: &Path) -> Loaded<Option<tm_check::transit::ModelBoardings>> {
    let path = results.join("transit_routes.csv");
    if !path.is_file() {
        return Ok(None);
    }
    let at = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    let mut r = csv::Reader::from_path(&path).map_err(|e| at(&e))?;
    let head = r.headers().map_err(|e| at(&e))?.clone();
    let col = |c: &str| {
        head.iter()
            .position(|h| h == c)
            .ok_or_else(|| at(&format!("the table has no column {c}")))
    };
    let (ip, i_feed, i_agency, i_class, i_b) = (
        col("period")?,
        col("feed_id")?,
        col("agency_name")?,
        col("class")?,
        col("boardings")?,
    );
    let mut sums: BTreeMap<(String, String, String), f64> = BTreeMap::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| at(&e))?;
        if &rec[ip] != "DAY" {
            continue;
        }
        let b: f64 = rec[i_b]
            .parse()
            .map_err(|_| at(&format!("boardings {:?} is not a number", &rec[i_b])))?;
        if !b.is_finite() || b < 0.0 {
            return Err(at(&format!("invalid boarding count {b}")));
        }
        *sums
            .entry((
                rec[i_feed].to_string(),
                rec[i_agency].to_string(),
                rec[i_class].to_string(),
            ))
            .or_default() += b;
    }
    let linked_by_class = read_linked_trips(results)?;
    let source = if linked_by_class.is_some() {
        "DAY boardings from results/transit_routes.csv and routed linked trips from results/transit_paths.csv. Removed demand and trips without routes are excluded from both totals."
    } else {
        "DAY boardings from results/transit_routes.csv. This run lacks a transit path table, so the linked-trip estimate uses resident trip choices before boundary and routing adjustments."
    };
    Ok(Some(tm_check::transit::ModelBoardings {
        linked_by_class,
        agencies: sums
            .into_iter()
            .map(
                |((feed_id, agency_name, class), boardings)| tm_check::transit::AgencyBoardings {
                    feed_id,
                    agency_name,
                    class,
                    boardings,
                },
            )
            .collect(),
        source: source.into(),
    }))
}

/// The clock hours of each period the pack's trip matrices are written for:
/// `CONSTANTS.time_periods` of `write_trip_matrices.yaml`, read through the
/// run's settings override folder as the demand model reads it. A period
/// whose last hour is before its first runs past midnight (EV: 19 to 2).
pub fn trip_matrix_periods(pack_dir: &Path, overrides: &Path) -> Loaded<Vec<(String, Vec<u32>)>> {
    let file = "write_trip_matrices.yaml";
    let pack = tm_abm::pack::Pack::open(pack_dir).map_err(|e| e.to_string())?;
    let dirs: Vec<PathBuf> = if overrides.is_dir() {
        vec![overrides.to_path_buf()]
    } else {
        Vec::new()
    };
    let config = pack
        .config_with_overrides(&dirs)
        .map_err(|e| e.to_string())?;
    let settings = config.model_settings(file).map_err(|e| e.to_string())?;
    let periods = settings
        .get("CONSTANTS")
        .and_then(|c| c.as_map())
        .and_then(|c| c.get("time_periods"))
        .and_then(|t| t.as_map())
        .ok_or_else(|| format!("{file} has no CONSTANTS.time_periods"))?;
    let mut out = Vec::new();
    for (label, v) in periods.iter() {
        let label = label
            .as_str()
            .ok_or_else(|| format!("{file}: a time period's label is not text"))?;
        let hour = |key: &str| -> Loaded<u32> {
            v.as_map()
                .and_then(|m| m.get(key))
                .and_then(|h| h.as_i64())
                .filter(|h| (0..24).contains(h))
                .map(|h| h as u32)
                .ok_or_else(|| format!("{file}: period {label} has no {key} from 0 to 23"))
        };
        let (first, last) = (hour("first_hour")?, hour("last_hour")?);
        let hours: Vec<u32> = if first <= last {
            (first..=last).collect()
        } else {
            (first..24).chain(0..=last).collect()
        };
        out.push((label.to_string(), hours));
    }
    Ok(out)
}

/// What the daily volumes stand for. `hours` counts the clock hours the
/// assigned periods cover; when they cover all 24 it is the sum of the
/// periods' own hours, so an hour two periods share shows as more than 24
/// and the comparison is refused instead of counting that traffic twice.
pub fn volume_basis(
    period_hours: &[(String, Vec<u32>)],
    assigned: &[String],
    all_households: bool,
) -> Loaded<VolumeBasis> {
    let mut covered = [0u32; 24];
    for p in assigned {
        let hours = period_hours
            .iter()
            .find(|(l, _)| l == p)
            .map(|(_, h)| h)
            .ok_or_else(|| {
                format!(
                    "the pack's trip-matrix settings define no hours for the assigned period {p}"
                )
            })?;
        for h in hours {
            covered[*h as usize] += 1;
        }
    }
    let distinct = covered.iter().filter(|c| **c > 0).count();
    let sum: u32 = covered.iter().sum();
    Ok(VolumeBasis {
        periods: assigned.to_vec(),
        hours: if distinct == 24 {
            sum as f64
        } else {
            distinct as f64
        },
        all_households,
    })
}

/// Whether the averaged volumes hold only iterations that simulated every
/// household: the last `averaged` iterations all have a sample share of 1.
pub fn average_is_every_household(sample_shares: &[f64], averaged: usize) -> bool {
    averaged >= 1
        && averaged <= sample_shares.len()
        && sample_shares[sample_shares.len() - averaged..]
            .iter()
            .all(|s| *s >= 1.0)
}

/// Where the block-group points come from, with the TIGER/Line year.
fn points_source(zones: &ZoneSystem) -> SourceNote {
    let mut methods: BTreeMap<&'static str, usize> = BTreeMap::new();
    for z in &zones.zones {
        *methods.entry(z.centroid_method.describe()).or_default() += 1;
    }
    let methods: Vec<String> = methods.iter().map(|(m, n)| format!("{n} {m}")).collect();
    SourceNote {
        dataset: "Zone centroids, one for each census block group that is a model zone (inputs/zone_crosswalk.csv)"
            .into(),
        publisher: "This app, from U.S. Census Bureau TIGER/Line block groups and census blocks".into(),
        vintage: zones.boundary_year.to_string(),
        detail: format!(
            "Block group boundaries from TIGER/Line {}; block points and 2020 Census counts from the TIGER/Line {} block file{}. Each point is the mean of the zone's block points ({}). The same points measure the model's commutes and the LODES flows.",
            zones.boundary_year,
            zones.block_year,
            if zones.jobs_years.is_empty() {
                String::new()
            } else {
                format!("; job weights from LODES ({})", zones.jobs_years.join(", "))
            },
            methods.join("; ")
        ),
    }
}

impl ModelSide {
    /// Builds the check's model inputs. An error here is a fault in the run
    /// folder itself (a results table that cannot be read, volumes that do
    /// not fit the network), not a gap in observed data.
    pub fn build(p: &ModelParts<'_>) -> Loaded<ModelSide> {
        let run = read_results(p.results)?;
        let crosswalk = ZoneCrosswalk::new(
            p.zones
                .zones
                .iter()
                .map(|z| (i64::from(z.zone_id), z.geoid.clone())),
        )
        .map_err(|e| e.to_string())?;
        let points: BTreeMap<String, LonLat> = p
            .zones
            .zones
            .iter()
            .map(|z| (z.geoid.clone(), z.centroid))
            .collect();

        // Links: class, direction, geometry, and the connected-network flag
        // come from the network through tm-check's own conversion. Daily
        // volumes are the averaged volumes summed over periods, then
        // classes, as results/link_volumes.csv sums them.
        let n = p.network.car.links.len();
        if p.volumes.len() != p.periods.len() {
            return Err(format!(
                "{} sets of period volumes for {} periods",
                p.volumes.len(),
                p.periods.len()
            ));
        }
        for (v, label) in p.volumes.iter().zip(&p.periods) {
            if v.ab.iter().chain(&v.ba).any(|c| c.len() != n) {
                return Err(format!(
                    "the {label} volumes do not have one value for each of the network's {n} links"
                ));
            }
        }
        let mut links = links_from_roadnet(p.network, &[]);
        for (l, (m, link)) in links.iter_mut().zip(&p.network.car.links).enumerate() {
            m.assignable = crate::external::assignable(link, p.usable_edge_links);
            let (mut ab, mut ba) = (0.0, 0.0);
            for v in p.volumes {
                ab += v.total_ab(l);
                ba += v.total_ba(l);
            }
            m.daily_ab = ab;
            m.daily_ba = if link.two_way() { ba } else { 0.0 };
        }

        let matrix = ZoneMatrix::new(
            p.am.zone_ids.clone(),
            p.am.time_min.clone(),
            p.am.distance_mi.clone(),
            &format!(
                "drive-alone time and distance on the fastest {COMMUTE_PERIOD} path, at the congested link times of the run's final averaged volumes"
            ),
        )
        .map_err(|e| e.to_string())?;

        let all_households = average_is_every_household(&p.sample_shares, p.iterations_averaged)
            && !run.is_sampled().map_err(|e| e.to_string())?;
        let basis = match &p.period_hours {
            Ok(h) => volume_basis(h, &p.periods, all_households),
            Err(e) => Err(e.clone()),
        };
        Ok(ModelSide {
            run,
            crosswalk,
            points,
            points_source: points_source(p.zones),
            matrix,
            links,
            road_labels: p
                .network
                .car
                .links
                .iter()
                .filter_map(|link| {
                    let name = link.name.as_deref().unwrap_or_default().trim();
                    let route = link.route_ref.as_deref().unwrap_or_default().trim();
                    let label = match (name, route) {
                        ("", "") => return None,
                        ("", r) => r.to_owned(),
                        (n, "") => n.to_owned(),
                        (n, r) if n == r => n.to_owned(),
                        (n, r) => format!("{n} ({r})"),
                    };
                    Some((link.id, label))
                })
                .collect(),
            basis,
            coverage: p.coverage.clone(),
            transit_boardings: read_transit_boardings(p.results)?,
        })
    }
}

// ---------------------------------------------------------------------------
// Observed data
// ---------------------------------------------------------------------------

/// The observed datasets, each read from the cache or the reason it could
/// not be.
#[derive(Clone, Debug)]
pub struct Observed {
    /// ACS tract tables B25044, B08301, B08303, and B08013.
    pub acs: Loaded<AcsData>,
    pub lodes: Loaded<LodesRegion>,
    /// Other states' LODES files, for residents who work outside the state.
    pub outbound: Loaded<LodesOutbound>,
    pub hpms: Loaded<HpmsRegion>,
    pub ntd: Loaded<NtdRegion>,
}

/// A data error as one plain sentence part.
fn why(e: &DataError) -> String {
    match e {
        DataError::MissingFromCache { items } => format!(
            "{} file(s) it needs are not in the data cache (the first: {})",
            items.len(),
            items
                .first()
                .map(|i| i.what.as_str())
                .unwrap_or("not named")
        ),
        other => other
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// A check can be refreshed long after a model has finished. In particular,
/// runs from before the primary-job switch used JT00 for workplace distance.
/// A refreshed comparison must not silently change the adjustment target.
#[derive(Clone, Debug, PartialEq)]
enum CommuteRequest {
    Current,
    Saved(JobType, u16),
    Unavailable(String),
}

impl CommuteRequest {
    fn from_summary(summary: &serde_json::Value) -> Self {
        let recorded = &summary["lodes"];
        let old = &summary["region_facts"]["commute"];
        let facts = if recorded["commute_study_states"].is_object() {
            &recorded["commute_study_states"]
        } else {
            old
        };
        if !facts.is_object() {
            // No commute comparison was available when this run finished.
            return Self::Current;
        }
        let code = recorded["commute_job_type"]
            .as_str()
            .or_else(|| facts["job_type"].as_str());
        let job = match code {
            Some("JT00") => JobType::JT00,
            Some("JT01") => JobType::JT01,
            // The previous layout stored the all-jobs count here and
            // recorded no separate employment or commuting job definition.
            None if recorded.is_null() && old["live_and_work_inside"].is_number() => JobType::JT00,
            _ => {
                return Self::Unavailable(
                    "The saved commute job definition cannot be identified.".into(),
                );
            }
        };
        match facts["lodes_year"]
            .as_str()
            .and_then(|s| s.parse::<u16>().ok())
        {
            Some(year) => Self::Saved(job, year),
            None => Self::Unavailable(
                "The saved commute counts do not identify one common LODES year.".into(),
            ),
        }
    }

    fn read(&self, session: &mut DataSession, region: &Region) -> tm_data::Result<LodesRegion> {
        match self {
            Self::Current => session.commuting_lodes(region),
            Self::Unavailable(message) => Err(DataError::Invalid(message.clone())),
            Self::Saved(job_type, year) => {
                let data = session.lodes(
                    region,
                    LodesOptions {
                        year: YearChoice::Year(*year),
                        job_type: *job_type,
                    },
                )?;
                if data.commuting_basis()? != (*job_type, *year) {
                    return Err(DataError::Invalid(format!(
                        "The run used LODES {} for {year}. The available files cover {}. The original comparison cannot be repeated.",
                        job_type.code(),
                        data.years()
                    )));
                }
                Ok(data)
            }
        }
    }
}

impl Observed {
    /// Reads every dataset through a session. The run passes a session that
    /// reads only the cache, so nothing here waits on a server.
    pub fn read(s: &mut DataSession, region: &Region) -> Observed {
        Self::with_commutes(s, region, &CommuteRequest::Current)
    }

    fn with_commutes(s: &mut DataSession, region: &Region, request: &CommuteRequest) -> Observed {
        let acs = s
            .acs_tract_tables(
                region,
                &tm_data::gather::REALITY_CHECK_TRACT_TABLES,
                AcsOptions::default(),
            )
            .map_err(|e| why(&e));
        let lodes = request.read(s, region).map_err(|e| why(&e));
        let outbound = match &lodes {
            Ok(l) => s.lodes_outbound(region, l).map_err(|e| why(&e)),
            Err(_) => Err("the region's own LODES files could not be read".to_string()),
        };
        let hpms = s.hpms(region, YearChoice::Latest).map_err(|e| why(&e));
        let ntd = s.ntd(region, YearChoice::Latest).map_err(|e| why(&e));
        Observed {
            acs,
            lodes,
            outbound,
            hpms,
            ntd,
        }
    }

    /// With nothing read, for a caller that has no cache.
    pub fn none(reason: &str) -> Observed {
        Observed {
            acs: Err(reason.into()),
            lodes: Err(reason.into()),
            outbound: Err(reason.into()),
            hpms: Err(reason.into()),
            ntd: Err(reason.into()),
        }
    }

    /// Why a comparison that was not made lacked its observed data, if that
    /// is why.
    fn gap(&self, key: &str) -> Option<String> {
        let (what, e) = match key {
            "vehicles_available" | "commute_mode" | "commute_time" => (
                "The American Community Survey tract tables (B25044, B08301, B08303, B08013)",
                self.acs.as_ref().err()?,
            ),
            "home_to_work_flows" | "commute_distance" => {
                ("LODES home-to-work data", self.lodes.as_ref().err()?)
            }
            "traffic_volumes" => ("HPMS traffic counts", self.hpms.as_ref().err()?),
            "transit" => ("National Transit Database data", self.ntd.as_ref().err()?),
            _ => return None,
        };
        Some(format!(
            "{what} could not be read from the data cache: {e}."
        ))
    }
}

// ---------------------------------------------------------------------------
// The check
// ---------------------------------------------------------------------------

/// Runs every comparison the inputs allow. A comparison whose observed data
/// is absent is listed under `not_run` with the reason the data is absent.
pub fn compute(model: &ModelSide, region: &Region, observed: &Observed) -> RealityCheck {
    let acs = observed.acs.as_ref().ok();
    let table = |id: &str| acs.and_then(|a| a.table(id));
    let traffic = match (&model.basis, &observed.hpms) {
        (Ok(basis), Ok(hpms)) => Some(TrafficInputs {
            links: &model.links,
            basis: basis.clone(),
            hpms,
            options: MatchOptions::default(),
        }),
        _ => None,
    };
    let inputs = RealityCheckInputs {
        run: &model.run,
        crosswalk: &model.crosswalk,
        region,
        acs: AcsInputs {
            b25044: table("B25044"),
            b08301: table("B08301"),
            b08303: table("B08303"),
            b08013: table("B08013"),
        },
        matrix: Some(&model.matrix),
        lodes: observed.lodes.as_ref().ok().map(|lodes| LodesInputs {
            lodes,
            outbound: observed.outbound.as_ref().ok(),
            districts: Districts::Tract,
            points: Some(PointInputs {
                block_groups: &model.points,
                source: model.points_source.clone(),
            }),
        }),
        traffic,
        ntd: observed.ntd.as_ref().ok(),
        transit_boardings: model.transit_boardings.as_ref(),
    };
    let mut rc = guarded(|| reality_check(&inputs));
    for n in &mut rc.not_run {
        if let Some(reason) = observed.gap(&n.key) {
            n.reason = reason;
        } else if n.key == "traffic_volumes"
            && let Err(e) = &model.basis
        {
            n.reason = format!(
                "Traffic volumes are not compared with HPMS counts: what the model's daily volumes stand for could not be established ({e})."
            );
        }
    }
    if let Some(c) = &model.coverage {
        tm_check::apply_coverage(&mut rc, c);
        for comparison in &mut rc.comparisons {
            if let Some(table) = comparison
                .tables
                .iter_mut()
                .find(|t| t.key == "route_differences")
            {
                label_route_examples(table, &model.road_labels);
            }
        }
    }
    rc
}

/// Preserve the agency route ID and keep the road name tied to the example,
/// since a single HPMS route can cover several differently named roads.
fn label_route_examples(table: &mut tm_check::report::Table, labels: &BTreeMap<i64, String>) {
    let Some(i) = table.columns.iter().position(|c| c.key == "example_link") else {
        return;
    };
    for row in &mut table.rows {
        if let Some(Cell::Text(id)) = row.cells.get(i)
            && let Ok(id) = id.parse::<i64>()
            && let Some(name) = labels.get(&id)
        {
            row.label.push_str(" · ");
            row.label.push_str(name);
        }
    }
}

/// Runs the check and, should it stop on a fault of its own (a panic on
/// observed data in a shape it has not met), returns a check with every
/// comparison listed as not made and the fault as the reason. The model's
/// results are finished by then, and a fault in the check must not cost the
/// planner the run.
fn guarded(check: impl FnOnce() -> RealityCheck) -> RealityCheck {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)) {
        Ok(rc) => rc,
        Err(fault) => {
            let what = fault
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| fault.downcast_ref::<&str>().copied())
                .unwrap_or("no message");
            RealityCheck {
                model_label: tm_check::UNCALIBRATED_LABEL.to_string(),
                comparisons: Vec::new(),
                not_run: tm_check::check::COMPARISONS
                    .iter()
                    .map(|(key, title)| NotRun {
                        key: (*key).to_string(),
                        title: (*title).to_string(),
                        reason: format!(
                            "The reality check stopped on an internal error before it could report ({what}), so no comparison was made. This is a fault in the program, not in the run; please report it."
                        ),
                    })
                    .collect(),
                unobserved: tm_check::unobserved::unobserved(),
                traffic_detail: None,
                adjustment: None,
            }
        }
    }
}

/// What to tell the planner about the check, as notices: one for each
/// comparison not made, and one when other states' LODES files are missing
/// (the flow comparison is still made, without those workers).
pub fn gap_notices(rc: &RealityCheck, observed: &Observed) -> Vec<String> {
    let mut out: Vec<String> = rc
        .not_run
        .iter()
        .map(|n| {
            format!(
                "Reality check: \"{}\" was not compared with observed data. {}",
                n.title, n.reason
            )
        })
        .collect();
    if observed.lodes.is_ok()
        && let Err(e) = &observed.outbound
    {
        out.push(format!(
            "Reality check: the LODES files of other states could not be read from the data cache ({e}), so residents who work in other states are not counted in the home-to-work flow comparison."
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// The digest
// ---------------------------------------------------------------------------

/// One comparison in a line: the headline model value, the observed value,
/// and the difference.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DigestLine {
    pub key: String,
    pub title: String,
    /// What is measured.
    pub measure: String,
    pub model: Option<f64>,
    pub observed: Option<f64>,
    /// Model minus observed, in `difference_unit`.
    pub difference: Option<f64>,
    pub unit: String,
    pub difference_unit: String,
    /// The observed dataset and its year.
    pub observed_source: String,
    /// The three numbers in a sentence.
    pub line: String,
    /// What must be read beside the numbers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beside: Vec<String>,
    /// Set when the run adjusted its constants to match this comparison
    /// (see `tm_check::Comparison::target`): the line then begins with
    /// [`TARGET_PREFIX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// How a digest line of a comparison used as a target begins.
pub const TARGET_PREFIX: &str = "Target of the constant adjustment, not a check. ";

/// The digest `summary.json` holds under [`SUMMARY_KEY`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Digest {
    pub about: String,
    /// The file with every table, note, and source.
    pub file: String,
    /// The label every comparison carries.
    pub model_label: String,
    pub comparisons: Vec<DigestLine>,
    pub not_run: Vec<NotRun>,
}

/// Where a comparison's headline numbers are, and how to say them.
struct Headline {
    table: &'static str,
    row: &'static str,
    model: &'static str,
    observed: &'static str,
    /// The table's own difference column, when it has one.
    difference: Option<&'static str>,
    measure: &'static str,
    unit: &'static str,
    difference_unit: &'static str,
    /// Short name of the observed dataset.
    source: &'static str,
    /// What follows the model and observed numbers in the sentence.
    model_suffix: &'static str,
    observed_suffix: &'static str,
    decimals: usize,
}

fn headline(key: &str) -> Option<Headline> {
    Some(match key {
        "vehicles_available" => Headline {
            table: "region",
            row: "mean",
            model: "model_share",
            observed: "acs_share",
            difference: Some("difference"),
            measure: "mean vehicles per household (4 or more counted as 4)",
            unit: "vehicles per household",
            difference_unit: "vehicles per household",
            source: "ACS",
            model_suffix: "",
            observed_suffix: "",
            decimals: 2,
        },
        "commute_mode" => Headline {
            table: "region",
            row: "drove_alone",
            model: "model_share",
            observed: "acs_share",
            difference: Some("difference"),
            measure: "workers who drove alone, as a share of workers who traveled to work",
            unit: "percent",
            difference_unit: "percentage points",
            source: "ACS",
            model_suffix: " percent",
            observed_suffix: " percent",
            decimals: 1,
        },
        "commute_time" => Headline {
            table: "bands",
            row: "mean",
            model: "model_share",
            observed: "acs_share",
            difference: Some("difference"),
            measure: "mean one-way commute time",
            unit: "minutes",
            difference_unit: "minutes",
            source: "ACS",
            model_suffix: " minutes",
            observed_suffix: " minutes",
            decimals: 1,
        },
        "home_to_work_flows" => Headline {
            table: "measures",
            row: "intra_share",
            model: "model",
            observed: "lodes",
            difference: None,
            measure: "home-to-work flows inside the region that stay in the home census tract",
            unit: "percent",
            difference_unit: "percentage points",
            source: "LODES",
            model_suffix: " percent",
            observed_suffix: " percent",
            decimals: 1,
        },
        "commute_distance" => Headline {
            table: "measures",
            row: "mean_straight",
            model: "model",
            observed: "lodes",
            difference: None,
            measure: "mean straight-line distance from home to work, inside the region",
            unit: "miles",
            difference_unit: "miles",
            source: "LODES",
            model_suffix: " miles",
            observed_suffix: " miles",
            decimals: 1,
        },
        "traffic_volumes" => Headline {
            table: "by_volume",
            row: "all",
            model: "model_vmt",
            observed: "count_vmt",
            difference: Some("vmt_difference"),
            measure: "vehicle miles a day on the count sections compared",
            unit: "vehicle miles per day",
            difference_unit: "percent of the count",
            source: "HPMS",
            model_suffix: "",
            observed_suffix: "",
            decimals: 0,
        },
        "transit" => Headline {
            table: "by_class",
            row: "fixed_route",
            model: "model_boardings",
            observed: "ntd_weekday_boardings",
            difference: None,
            measure: "fixed-route transit boardings on a weekday",
            unit: "boardings per weekday",
            difference_unit: "boardings (model minus NTD)",
            source: "NTD",
            model_suffix: " boardings",
            observed_suffix: " boardings",
            decimals: 0,
        },
        // A run with no transit assignment: linked trips beside boardings.
        "transit_linked" => Headline {
            table: "by_class",
            row: "fixed_route",
            model: "model_trips",
            observed: "ntd_weekday_boardings",
            difference: None,
            measure: "fixed-route transit on a weekday, model linked trips beside NTD boardings",
            unit: "linked trips (model) and boardings (NTD) per weekday",
            difference_unit: "(model linked trips minus NTD boardings)",
            source: "NTD",
            model_suffix: " linked trips",
            observed_suffix: " boardings",
            decimals: 0,
        },
        _ => return None,
    })
}

fn number(v: f64, decimals: usize) -> String {
    if decimals == 0 {
        thousands(v)
    } else {
        format!("{v:.decimals$}")
    }
}

/// A difference with its sign; a value that rounds to zero has none.
fn signed(v: f64, decimals: usize) -> String {
    let body = number(v.abs(), decimals);
    let zero = body.chars().all(|c| matches!(c, '0' | '.' | ','));
    match (zero, v > 0.0) {
        (true, _) => body,
        (false, true) => format!("+{body}"),
        (false, false) => format!("-{body}"),
    }
}

/// A cell as a number, or the reason it has none.
fn value(c: &Comparison, table: &str, row: &str, column: &str) -> std::result::Result<f64, String> {
    match c.table(table).and_then(|t| t.cell(row, column)) {
        Some(Cell::Number(v)) => Ok(*v),
        Some(Cell::Missing(why)) | Some(Cell::Text(why)) => Err(why.clone()),
        None => Err(format!(
            "the comparison has no {table} table with row {row} and column {column}"
        )),
    }
}

fn said(v: &std::result::Result<f64, String>, decimals: usize, suffix: &str) -> String {
    match v {
        Ok(v) => format!("{}{suffix}", number(*v, decimals)),
        Err(why) => format!("none ({why})"),
    }
}

/// What must be read beside a comparison's headline.
fn beside(c: &Comparison) -> Vec<String> {
    let mut out = Vec::new();
    match c.key.as_str() {
        "commute_mode" => {
            let model = value(c, "region", "work_from_home", "model_share_all");
            let acs = value(c, "region", "work_from_home", "acs_share_all");
            let moe = value(c, "region", "work_from_home", "acs_share_moe");
            if let (Ok(m), Ok(a), Ok(e)) = (&model, acs, moe) {
                out.push(format!(
                    "Worked from home, as a share of all workers: model {m:.1} percent, ACS {a:.1} percent (plus or minus {e:.1} points). The shares above compare commuters on both sides."
                ));
            } else if let Err(why) = model {
                out.push(format!("Worked from home: no model share ({why})."));
            }
            if c
                .notes
                .iter()
                .any(|n| n == crate::options::TELECOMMUTE_CHECK_NOTE)
            {
                out.push(crate::options::TELECOMMUTE_CHECK_NOTE.to_string());
            }
        }
        "commute_time" => out.push(
            "The model time is the drive time between the home and work zones for every commuter, whatever the mode; the ACS time is what workers report, door to door, by every mode."
                .to_string(),
        ),
        "home_to_work_flows" => {
            // The commuting shares across the region boundary, from LODES.
            let year = c
                .sources
                .first()
                .map(|s| s.vintage.clone())
                .unwrap_or_default();
            // Same-year flows leave some jobs unaccounted for. Do not
            // infer an external commute from the unaccounted remainder.
            let share = |row| value(c, "external", row, "lodes_share");
            if let (Ok(outside), Ok(inbound), Ok(other_in)) = (
                share("residents_work_out_same_states"),
                share("jobs_held_same_states"),
                share("jobs_held_other_states"),
            ) {
                let other = share("residents_work_other_states");
                let qualifier = if other.is_err() { "at least " } else { "" };
                out.push(format!(
                    "LODES ({year}) records {qualifier}{:.1} percent of residents' jobs outside the region in same-year flows. People who live outside hold {:.1} percent of jobs in the region. This comparison covers workplace choices in the resident table. The road model handles trips through boundary stations separately.",
                    outside + other.unwrap_or_default(),
                    inbound + other_in
                ));
            }
        }
        "traffic_volumes" => {
            let (table, row) = if c.table("by_input_use").is_some() { ("by_input_use", "other") } else { ("by_volume", "all") };
            let compared = value(c, table, row, "count_sections");
            let rmse = value(c, table, row, "pct_rmse");
            out.extend(c.summary.iter().filter(|s| s.starts_with("Of the matched count sections") || s.starts_with("The original HPMS inputs")).cloned());
            let matched = value(c, "match_rate", "all", "matched_share");
            if let (Ok(n), Ok(rmse), Ok(matched)) = (compared, rmse, matched) {
                out.push(format!(
                    "{} count sections compared{}. Percent root mean square error is {:.0}. Of the HPMS sections with a count, {:.1} percent matched a model road.",
                    thousands(n),
                    if row == "other" { " after excluding direct boundary inputs" } else { "" },
                    rmse,
                    matched
                ));
            }
            out.push(
                c.summary
                    .iter()
                    .find(|s| {
                        tm_check::check::COVERAGE_PREFIXES
                            .iter()
                            .any(|p| s.starts_with(p))
                    })
                    .cloned()
                    .unwrap_or_else(|| VOLUMES_RUN_LOW.to_string()),
            );
        }
        "transit" => {
            if let Ok(linked) = value(c, "by_class", "fixed_route", "model_trips")
                && value(c, "by_class", "fixed_route", "model_boardings").is_ok()
            {
                out.push(format!(
                    "Model linked transit trips, counted once however many vehicles they board: {}.",
                    thousands(linked)
                ));
            }
            out.push(
                c.summary
                    .iter()
                    .find(|s| s.contains("transfer"))
                    .cloned()
                    .unwrap_or_else(|| {
                        "A boarding is counted at every transfer and a linked trip once, so boardings exceed linked trips by the share of riders who transfer.".to_string()
                    }),
            )
        }
        _ => {}
    }
    out
}

fn digest_line(c: &Comparison, unconfirmed: bool) -> Option<DigestLine> {
    let mut h = headline(&c.key)?;
    if c.key == "traffic_volumes" && c.table("by_input_use").is_some() {
        h.table = "by_input_use";
        h.row = "other";
        h.measure = "vehicle miles per day on matched sections excluding direct boundary inputs";
    }
    if c.key == "transit" && value(c, h.table, h.row, h.model).is_err() {
        h = headline("transit_linked")?;
    }
    let model = value(c, h.table, h.row, h.model);
    let observed = value(c, h.table, h.row, h.observed);
    let difference = match h.difference {
        Some(col) => value(c, h.table, h.row, col),
        None => match (&model, &observed) {
            (Ok(m), Ok(o)) => Ok(m - o),
            _ => Err("one side has no value".to_string()),
        },
    };
    let vintage = c
        .sources
        .first()
        .map(|s| s.vintage.clone())
        .unwrap_or_default();
    let observed_source = format!("{} ({vintage})", h.source);
    let line = format!(
        "{}{}: {}. Model {}, {observed_source} {}, difference {}.",
        if unconfirmed {
            concat!(
                "Original target unconfirmed. The observations may overlap. ",
                "Do not treat this as independent validation. "
            )
        } else if c.target.is_some() {
            TARGET_PREFIX
        } else {
            ""
        },
        c.title,
        h.measure,
        said(&model, h.decimals, h.model_suffix),
        said(&observed, h.decimals, h.observed_suffix),
        match &difference {
            Ok(d) => format!("{} {}", signed(*d, h.decimals), h.difference_unit),
            Err(why) => format!("none ({why})"),
        }
    );
    Some(DigestLine {
        key: c.key.clone(),
        title: c.title.clone(),
        measure: h.measure.to_string(),
        model: model.ok(),
        observed: observed.ok(),
        difference: difference.ok(),
        unit: h.unit.to_string(),
        difference_unit: h.difference_unit.to_string(),
        observed_source,
        line,
        beside: beside(c),
        target: c.target.clone(),
    })
}

/// The digest of a check, for `summary.json` and the command line.
pub fn digest(rc: &RealityCheck) -> Digest {
    Digest {
        about: DIGEST_ABOUT.to_string(),
        file: CHECK_FILE.to_string(),
        model_label: rc.model_label.clone(),
        comparisons: rc
            .comparisons
            .iter()
            .filter_map(|c| {
                let unconfirmed = rc
                    .adjustment
                    .as_ref()
                    .is_some_and(|a| a.unconfirmed_targets.contains(&c.key));
                digest_line(c, unconfirmed)
            })
            .collect(),
        not_run: rc.not_run.clone(),
    }
}

/// The digest as the command line prints it.
pub fn digest_text(d: &Digest) -> Vec<String> {
    let mut out = vec![
        format!(
            "Reality check: the model beside public observed data ({} of {} comparisons made; {} has every table, note, and source).",
            d.comparisons.len(),
            d.comparisons.len() + d.not_run.len(),
            d.file
        ),
        d.model_label.clone(),
    ];
    for c in &d.comparisons {
        out.push(format!("  {}", c.line));
        for b in &c.beside {
            out.push(format!("      {b}"));
        }
    }
    for n in &d.not_run {
        out.push(format!("  Not compared: {}. {}", n.title, n.reason));
    }
    out
}

/// The digest a run folder's `summary.json` holds, if it has one.
pub fn read_digest(run_dir: &Path) -> Option<Digest> {
    let v: serde_json::Value = read_json(&run_dir.join("summary.json")).ok()?;
    serde_json::from_value(v.get(SUMMARY_KEY)?.clone()).ok()
}

// ---------------------------------------------------------------------------
// summary.json with and without the digest
// ---------------------------------------------------------------------------
//
// `summary.json` is pretty-printed JSON with its keys in order (serde_json's
// map is ordered by key). The digest is put in and taken out as text, at the
// place the key sorts to, so the rest of the file is the same bytes with or
// without it: reading the file as numbers and writing it again could change
// the last digit of a float.

/// `summary.json` text with the digest entry removed. Text with no such
/// entry comes back unchanged. The results hash covers this form.
pub fn summary_without_digest(text: &str) -> String {
    crate::outputs::without_member(text, SUMMARY_KEY)
}

/// `summary.json` text with the digest put in (replacing one already there),
/// exactly as serde_json would have printed the summary with that key.
pub fn summary_with_digest(text: &str, d: &Digest) -> Result<String> {
    let bad = |m: &str| RunError::Io {
        path: "summary.json".into(),
        message: format!("the reality check digest cannot be added: {m}"),
    };
    let core = summary_without_digest(text);
    // As a value first: its keys print in order, like the summary's own.
    let value = serde_json::to_value(d).map_err(|e| bad(&e.to_string()))?;
    let pretty = serde_json::to_string_pretty(&value).map_err(|e| bad(&e.to_string()))?;
    let mut member: Vec<String> = pretty
        .lines()
        .enumerate()
        .map(|(k, l)| {
            if k == 0 {
                format!("  \"{SUMMARY_KEY}\": {l}")
            } else {
                format!("  {l}")
            }
        })
        .collect();
    let mut lines: Vec<String> = core.split('\n').map(str::to_string).collect();
    if lines.first().map(String::as_str) != Some("{") {
        return Err(bad(
            "the file is not a JSON object printed one member to a line",
        ));
    }
    let after = lines
        .iter()
        .position(|l| member_key(l).is_some_and(|k| k > SUMMARY_KEY));
    match after {
        Some(k) => {
            member.last_mut().expect("a member has a line").push(',');
            lines.splice(k..k, member);
        }
        None => {
            let close = lines
                .iter()
                .rposition(|l| l == "}")
                .ok_or_else(|| bad("the file has no closing brace"))?;
            if close > 1 {
                lines[close - 1].push(',');
            }
            lines.splice(close..close, member);
        }
    }
    Ok(lines.join("\n"))
}

// ---------------------------------------------------------------------------
// The step of a run
// ---------------------------------------------------------------------------

fn commute_period_index() -> usize {
    PERIODS
        .iter()
        .position(|p| *p == COMMUTE_PERIOD)
        .expect("AM is one of the model's periods")
}

fn parts<'a>(
    st: &'a RegionState,
    am: &'a CarSkims,
    period_hours: Loaded<Vec<(String, Vec<u32>)>>,
    results: &'a Path,
) -> ModelParts<'a> {
    let fb = st.feedback.as_ref().expect("the loop ran");
    let ext = st.external.as_ref();
    ModelParts {
        zones: st.zones(),
        network: st.network(),
        volumes: &fb.volumes,
        periods: fb
            .iterations
            .last()
            .map(|r| r.assignment.iter().map(|a| a.period.clone()).collect())
            .unwrap_or_default(),
        am,
        sample_shares: fb.iterations.iter().map(|r| r.sample_share).collect(),
        iterations_averaged: fb.iterations_averaged,
        period_hours,
        results,
        usable_edge_links: ext.map_or(&[], |e| e.usable_edge_links.as_slice()),
        coverage: ext.map(coverage),
    }
}

/// The sentence on what the model's volumes hold, for a run with external
/// and truck travel.
pub fn coverage(e: &crate::external::ExternalSetup) -> tm_check::TrafficCoverage {
    let counted = e.stations.iter().filter(|s| s.count.is_some()).count();
    tm_check::TrafficCoverage {
        input_counts: e
            .stations
            .iter()
            .filter_map(|s| s.count.as_ref())
            .map(|c| tm_check::traffic::InputCount {
                layer: c.layer.clone(),
                objectid: c.objectid,
                route_id: c.route_id.clone(),
                aadt: c.aadt,
            })
            .chain(e.corridors.iter().flat_map(|c| c.inputs()))
            .collect(),
        includes: format!(
            "Model volumes include residents' travel, commuting across the region's edge from LODES, through and non-work traffic at {} external stations ({} sized from an HPMS count there, the rest from a class median), and trucks and commercial vehicles from national rates. The resident model keeps residents' non-work trips inside the region, so {:.1} percent of the non-work traffic at the stations is taken as residents' (from three Texas external surveys) and that many trips come out of the resident model's own. They leave out visitors staying in the region, students' trips to schools outside it, and traffic on local roads that cross the edge. None of it is calibrated to local data.",
            e.stations.len(),
            counted,
            100.0 * crate::external::factors::NONWORK_RESIDENT_SHARE
        ),
    }
}

/// The reality check as a step of the outputs stage: builds the inputs from
/// what the run holds, reads the observed data from the cache, writes
/// `reality_check.json`, raises a notice for each comparison not made, and
/// returns the digest for `summary.json`.
pub fn check_step(ctx: &mut RunContext<'_>, st: &RegionState) -> Result<Digest> {
    let stage = Stage::WriteOutputs;
    let t0 = std::time::Instant::now();
    ctx.step("reality check: the model beside observed data", 0, 1);
    let skims = st.skims.as_ref().expect("skims");
    let period_hours = trip_matrix_periods(&ctx.opts.pack_dir, &ctx.paths.configs_override());
    let results = ctx.paths.results.clone();
    let model = ModelSide::build(&parts(
        st,
        &skims.car[commute_period_index()],
        period_hours,
        &results,
    ))
    .map_err(|e| RunError::stage(stage, format!("reality check: {e}")))?;
    // The cache only: the fetch stage downloaded what could be had.
    let mut s = ctx.session(false)?;
    let observed = Observed::read(&mut s, st.region());
    ctx.take_ledger(&mut s);
    let mut rc = compute(&model, st.region(), &observed);
    let adjusted = crate::adjust::relabel_check(&mut rc, &ctx.paths.root)?;
    crate::options::note_check(
        &mut rc,
        crate::options::Used {
            telecommute: ctx.opts.telecommute,
            mtc_volume_delay: ctx.opts.mtc_volume_delay,
            explicit_error_terms: ctx.opts.explicit_error_terms,
            vehicles: ctx.opts.vehicles,
            school_escorting: ctx.opts.school_escorting,
        },
    );
    if ctx.opts.vehicles {
        crate::vehicles::note_check(&mut rc, &model, &observed, &results)?;
    }
    for n in gap_notices(&rc, &observed) {
        ctx.warning("reality-check", n);
    }
    write_check_file(&ctx.paths.root, &rc)?;
    ctx.info(
        "reality-check",
        format!(
            "{CHECK_FILE} sets the model beside public observed data: {} of {} comparisons were made. {} The file and its digest in summary.json are outside results_sha256, because observed data can be revised by its publisher.",
            rc.comparisons.len(),
            rc.comparisons.len() + rc.not_run.len(),
            status_sentence(adjusted)
        ),
    );
    ctx.time_step(None, "reality_check", t0.elapsed().as_secs_f64());
    Ok(digest(&rc))
}

/// What the check's notice says about the model: uncalibrated, or adjusted
/// to local data with its targets marked.
fn status_sentence(adjusted: bool) -> &'static str {
    if adjusted {
        "This run used local observations to adjust constants. Only comparisons with the original source year and observed target values are marked as targets. Other observations can share inputs. A close match alone does not establish accuracy."
    } else {
        "The model is uncalibrated, and nothing in the file marks a result as acceptable or not."
    }
}

/// Writes `reality_check.json`: `RealityCheck::to_json` and a final newline.
fn write_check_file(root: &Path, rc: &RealityCheck) -> Result<()> {
    let mut text = rc.to_json();
    text.push('\n');
    write_file(&root.join(CHECK_FILE), text)
}

// ---------------------------------------------------------------------------
// The check for a finished run folder
// ---------------------------------------------------------------------------

/// What `travel-model check` needs.
#[derive(Clone, Debug)]
pub struct CheckOptions {
    /// A finished run folder.
    pub run_dir: PathBuf,
    /// The data cache; by default the cache the run was made on.
    pub cache_dir: Option<PathBuf>,
    /// The model pack the run used.
    pub pack_dir: PathBuf,
    /// Read only the cache. Otherwise observed data the cache lacks is
    /// downloaded first.
    pub offline: bool,
}

/// What a recomputed check wrote.
#[derive(Clone, Debug)]
pub struct CheckReport {
    pub check_file: PathBuf,
    pub cache_dir: PathBuf,
    pub digest: Digest,
    /// The run's results hash, which the check does not change.
    pub results_hash: String,
    /// Earlier manifests did not record the working files used by the check.
    pub working_files_verified: bool,
}

fn not_a_run(dir: &Path, lacks: &str) -> RunError {
    RunError::Usage(format!(
        "{} is not a finished run folder of this program: it has no {lacks}",
        dir.display()
    ))
}

/// The check's model inputs and the region, read from a finished run folder
/// without running the model: the run's saved zones, network, and averaged
/// volumes (`work/`), the congested AM skim rebuilt from them as the loop
/// does, and the final tables (`results/`). `pack_dir` must be the run's
/// pack; another pack leaves the volume basis unestablished, and the
/// traffic comparison is then not made.
pub fn read_saved_model(
    dir: &Path,
    pack_dir: &Path,
    progress: &mut dyn FnMut(&str),
) -> Result<(ModelSide, Region)> {
    let paths = crate::context::RunPaths::new(dir);
    let run_json = dir.join("run.json");
    if !run_json.is_file() {
        return Err(not_a_run(dir, "run.json"));
    }
    let record: serde_json::Value = read_json(&run_json)?;
    if record["program"].as_str() != Some("travel-model") {
        return Err(not_a_run(dir, "run.json written by travel-model"));
    }
    let state = paths.work.join("state");
    let needed = [
        (
            dir.join("summary.json"),
            "summary.json (the run did not finish)",
        ),
        (
            paths.results.join("households.csv"),
            "results/households.csv",
        ),
        (state.join("zones.json"), "work/state/zones.json"),
        (state.join("network.json"), "work/state/network.json"),
        (
            paths.work.join("feedback").join("state.json"),
            "work/feedback/state.json",
        ),
    ];
    for (p, what) in &needed {
        if !p.is_file() {
            return Err(not_a_run(dir, what));
        }
    }
    let counties: Vec<String> = record["counties"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let fetch_state = state.join("fetch.json");
    let region = if fetch_state.is_file() {
        crate::data::read_saved_region(&fetch_state, &counties)?
    } else {
        crate::data::region_of(&counties, None)?
    };

    progress("reading the run's zones, network, and averaged volumes");
    let stage = Stage::WriteOutputs;
    let zones = crate::regionbuild::read_saved_zones(&state.join("zones.json"))?;
    let network: RoadNetwork = read_json(&state.join("network.json"))?;
    let fb = crate::feedback::read_saved_result(&paths.work.join("feedback").join("state.json"))?;
    progress("rebuilding the congested AM road skim from the averaged volumes");
    let p = commute_period_index();
    if fb.volumes.len() != PERIODS.len() {
        return Err(RunError::stage(
            stage,
            format!(
                "the run folder holds volumes for {} periods, not {}",
                fb.volumes.len(),
                PERIODS.len()
            ),
        ));
    }
    let zm = tm_roadnet::connect_zones(
        &network,
        &crate::regionbuild::zone_inputs(&zones),
        &crate::regionbuild::CONNECTORS,
    )
    .map_err(|e| RunError::stage(stage, format!("connecting zones: {e}")))?;
    let times = crate::assign::link_times(&network, &fb.volumes[p], p)
        .map_err(|e| RunError::stage(stage, e))?;
    let am = crate::skims::clean_car(
        zm.car_skims(&times)
            .map_err(|e| RunError::stage(stage, format!("the congested AM skim: {e}")))?,
    );

    // The pack gives the periods' clock hours, so it must be the run's pack.
    let pack_sha = record["model_pack"]["sha256_of_files"].as_str();
    let period_hours = match crate::context::folder_digest(pack_dir) {
        Ok(sha) if Some(sha.as_str()) == pack_sha => {
            trip_matrix_periods(pack_dir, &paths.configs_override())
        }
        Ok(_) => Err(format!(
            "the model pack at {} is not the pack this run used (its files have another checksum), so the hours its assignment periods cover cannot be read; pass the run's pack with --pack",
            pack_dir.display()
        )),
        Err(e) => Err(format!("the model pack cannot be read: {e}")),
    };
    // External stations, in a run that set them up.
    let external_file = state.join("external.json");
    let external = if external_file.is_file() {
        Some(read_json::<crate::external::ExternalSetup>(&external_file)?)
    } else {
        None
    };
    let st = RegionState {
        zones: Some(zones),
        network: Some(network),
        feedback: Some(fb),
        external,
        ..RegionState::default()
    };
    progress("reading the final tables");
    let model = ModelSide::build(&parts(&st, &am, period_hours, &paths.results))
        .map_err(|e| RunError::stage(stage, format!("reality check: {e}")))?;
    Ok((model, region))
}

/// Compare a finished study against the current observations in a new
/// export. Never rewrite the original study or bless edited files.
pub fn recompute(opts: &CheckOptions, progress: &mut dyn FnMut(&str)) -> Result<CheckReport> {
    repeat_check(opts, false, progress)
}

/// Opt in to an explicitly unverified reconstruction of a legacy run.
/// Still require the original outputs to pass full manifest verification.
pub fn recompute_legacy(
    opts: &CheckOptions,
    progress: &mut dyn FnMut(&str),
) -> Result<CheckReport> {
    repeat_check(opts, true, progress)
}

fn repeat_check(
    opts: &CheckOptions,
    legacy: bool,
    progress: &mut dyn FnMut(&str),
) -> Result<CheckReport> {
    let dir = &opts.run_dir;
    // An empty folder or a paused run is a usage error. Check for the
    // completion records without reading any unverified study contents.
    for (name, reason) in [
        ("run.json", "run.json"),
        ("summary.json", "summary.json (the run did not finish)"),
        (
            "manifest.json",
            "manifest.json (no original file checksums)",
        ),
    ] {
        let path = dir.join(name);
        if !path.try_exists().map_err(|e| RunError::io(&path, e))? {
            return Err(not_a_run(dir, reason));
        }
    }
    progress("verifying the saved study and reconstruction files");
    let evidence = refresh::Evidence::read(opts, legacy)?;
    let (model, region) = read_saved_model(dir, &opts.pack_dir, progress)?;
    let paths = crate::context::RunPaths::new(dir);
    let summary_file = dir.join("summary.json");
    let commute = CommuteRequest::from_summary(&read_json(&summary_file)?);
    let stage = Stage::WriteOutputs;

    // The cache: the one the run was made on, unless another is named.
    let cache_dir = match &opts.cache_dir {
        Some(c) => c.clone(),
        None => read_json::<serde_json::Value>(&paths.work.join("resume.json"))
            .ok()
            .and_then(|v| v["cache_dir"].as_str().map(PathBuf::from))
            .ok_or_else(|| {
                RunError::Usage(format!(
                    "{} does not record its data cache; name it with --cache",
                    dir.display()
                ))
            })?,
    };
    // A cache in the run could change the evidence during a download.
    let canonical = |p: &Path| p.canonicalize().map_err(|e| RunError::io(p, e));
    let study = canonical(dir)?;
    let parent = cache_dir
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or_else(|| Path::new("."));
    if canonical(parent)?.starts_with(&study) {
        return Err(RunError::Usage(
            "Choose a public data cache outside the study folder.".into(),
        ));
    }
    let session = |mode: NetworkMode| -> Result<DataSession> {
        let mut o = SessionOptions::new(&cache_dir);
        o.mode = mode;
        DataSession::new(o).map_err(|e| RunError::Data {
            message: format!(
                "the data cache at {} cannot be used: {e}",
                cache_dir.display()
            ),
            missing: Vec::new(),
        })
    };
    let mut notices: Vec<RunNotice> = Vec::new();
    let mut ledger = tm_data::Ledger::default();
    if !opts.offline {
        progress("downloading observed data the cache lacks");
        let steps: Vec<_> = tm_data::gather::model_input_steps()
            .into_iter()
            .filter(|s| CHECK_STEPS.contains(&s.id.as_str()))
            .map(|step| {
                if step.id != "lodes-outbound" || commute == CommuteRequest::Current {
                    return step;
                }
                let saved = commute.clone();
                tm_data::gather::GatherStep::new(
                    "lodes-outbound",
                    "LODES commute flows on the original basis",
                    move |s, r| {
                        let l = saved.read(s, r)?;
                        s.lodes_outbound(r, &l).map(|_| ())
                    },
                )
            })
            .collect();
        let mut s = session(NetworkMode::Online)?;
        let report = tm_data::gather::fetch(&mut s, &steps, &region, &mut |_, _| {});
        for (title, why) in crate::data::check_data_gaps(&report) {
            notices.push(RunNotice::warning(
                stage.id(),
                "reality-check-data",
                format!(
                    "{title}: not available ({why}). The reality check lists each comparison that needs it as not made."
                ),
            ));
        }
    }
    progress("reading the observed data from the cache");
    let mut s = session(NetworkMode::Offline)?;
    let observed = Observed::with_commutes(&mut s, &region, &commute);
    let read = s.take_ledger();
    for n in &read.notices {
        notices.push(crate::notice::from_data(stage.id(), n));
    }
    ledger.merge(read);
    progress("comparing the model with the observed data");
    let mut rc = compute(&model, &region, &observed);
    let adjusted = crate::adjust::relabel_check(&mut rc, dir)?;
    let used = crate::options::used(dir)?;
    crate::options::note_check(&mut rc, used);
    if used.vehicles {
        crate::vehicles::note_check(&mut rc, &model, &observed, &paths.results)?;
    }
    if !evidence.verified_work {
        let warning = "Unverified reconstruction. The earlier study did not record checksums for its working files.";
        rc.model_label = format!("{warning} {}", rc.model_label);
        for c in &mut rc.comparisons {
            c.model_label = rc.model_label.clone();
        }
        notices.push(RunNotice::warning(stage.id(), "reality-check", warning));
    }
    for n in gap_notices(&rc, &observed) {
        notices.push(RunNotice::warning(stage.id(), "reality-check", n));
    }
    notices.push(RunNotice::info(
        stage.id(),
        "reality-check",
        format!(
            "{CHECK_FILE} was computed for this finished run by `travel-model check`, without running the model again: {} of {} comparisons were made. The congested AM road skim was rebuilt from the run's saved network and averaged volumes. {}",
            rc.comparisons.len(),
            rc.comparisons.len() + rc.not_run.len(),
            status_sentence(adjusted)
        ),
    ));

    let digest = digest(&rc);
    progress("verifying the study again before exporting the comparison");
    if evidence != refresh::Evidence::read(opts, legacy)? {
        return Err(RunError::Usage(
            "The study changed during the comparison. No report was exported.".into(),
        ));
    }
    let check_file = evidence.publish(dir, &rc, &digest, &notices, &ledger)?;
    Ok(CheckReport {
        check_file,
        cache_dir,
        digest,
        results_hash: evidence.results,
        working_files_verified: evidence.verified_work,
    })
}

/// The files the results hash covers whose bytes differ from the checksums
/// `manifest.json` lists for them, with files the hash covers that the
/// manifest does not list; `None` when the folder has no manifest with a
/// file list. `summary.json` is compared without its reality check digest.
/// It tells a changed result apart from a manifest written under an earlier
/// rule for what the hash covers (before the build identity was left out).
pub fn hashed_files_changed(dir: &Path) -> Result<Option<Vec<String>>> {
    let Ok(m) = read_json::<serde_json::Value>(&dir.join("manifest.json")) else {
        return Ok(None);
    };
    let Some(listed) = m["files"].as_array() else {
        return Ok(None);
    };
    let mut changed = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let files = crate::outputs::manifest_paths(dir)?;
    let actual: std::collections::BTreeSet<_> = files.iter().map(String::as_str).collect();
    for e in listed.iter().filter(|e| e["repeats"] == true) {
        let Some(rel) = e["path"].as_str() else {
            continue;
        };
        // Only read paths discovered in the model directories, never an
        // arbitrary name supplied by an older or damaged manifest.
        if !crate::outputs::in_results_hash(rel) {
            continue;
        }
        if !actual.contains(rel) {
            changed.push(rel.to_string());
            continue;
        }
        seen.insert(rel.to_string());
        let want = if rel == "summary.json" {
            e.get("sha256_without_reality_check")
                .unwrap_or(&e["sha256"])
                .as_str()
        } else {
            e["sha256"].as_str()
        };
        let p = dir.join(rel);
        let now = if !p.is_file() {
            None
        } else if rel == "summary.json" {
            let text = std::fs::read_to_string(&p).map_err(|e| RunError::io(&p, e))?;
            Some(tm_data::sha256::sha256_hex(
                summary_without_digest(&text).as_bytes(),
            ))
        } else {
            Some(
                tm_data::sha256::sha256_file(&p)
                    .map_err(|e| RunError::io(&p, e))?
                    .0,
            )
        };
        if now.as_deref() != want || want.is_none() {
            changed.push(rel.to_string());
        }
    }
    for rel in files {
        if crate::outputs::in_results_hash(&rel) && !seen.contains(&rel) {
            changed.push(rel);
        }
    }
    Ok(Some(changed))
}

#[cfg(test)]
mod tests;

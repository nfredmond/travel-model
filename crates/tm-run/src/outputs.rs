//! Stage 9, the run folder: results tables, link volumes with geometry,
//! zone summaries, the run summary for the app's results screen, notices,
//! provenance, timings, and a manifest of files written by the model.
//!
//! Every table carries a `model_status` column, and every JSON and GeoJSON
//! file a `model_status` field, with [`crate::MODEL_STATUS`], or, in a run
//! that adjusted its constants, the adjusted label ([`crate::adjust`]).
//! Files the stages before the feedback loop write keep
//! [`crate::MODEL_STATUS`]: those stages run the same way in both kinds of
//! run.
//!
//! Files that must repeat byte for byte for the same data and seed are
//! marked `repeats: true` in `manifest.json`, and `results_sha256` covers
//! exactly those: what the model was given and what it produced (`inputs/`,
//! `results/`, `run.json`, `summary.json`, `README.txt`). Four files are
//! listed with their own checksums and left out of it (see
//! [`in_results_hash`]): `timings.json` records the clock and the machine,
//! `provenance.json` records when and how each dataset was downloaded,
//! `notices.json` carries the builders' notices, some of which state the
//! date a file was checked or what the cache held, and `reality_check.json`
//! sets the model beside observed data that its publisher can revise and
//! that may not be reachable on the day of a run. For the same reason the
//! hash covers `summary.json` without its `reality_check` entry, the digest
//! of that file (see [`crate::check`]).
//!
//! The hash also covers `run.json` without its `build` and `run_key`
//! values ([`RUN_JSON_UNHASHED`]). The build identity is a hash of the
//! source of every linked crate, so it moves with any edit, even to a
//! comment; left in, the hash could not show that a code change left the
//! results alone. The identity stays in `run.json` and in the run key, so a
//! resumed run still cannot mix code versions.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_core::table::{Column, Table};

use crate::context::{RunContext, list_files, write_file, write_json};
use crate::regionbuild::{RegionState, add_geojson_status};
use crate::skims::{PERIODS, SkimSet};
use crate::tables::{CsvOut, float, table_csv};
use crate::{MODEL_STATUS, Result, RunError, Stage};

/// Limitations that apply to the actual settings of this run.
fn model_limits(hybrid: bool, adjusted: bool) -> Vec<&'static str> {
    vec![
        "Commercial travel uses 1996 national truck rates from the FHWA Quick Response Freight Manual and available HPMS counts. Local freight movements can differ from these estimates.",
        "Through travel and non-work trips across the boundary use available HPMS counts and estimates at uncounted stations. The model omits external trips on local roads, ferry and airport traffic, and visitors staying in the region.",
        "The resident trip tables place workplaces inside the region. For road and transit loading, LODES estimates the share of work and at-work trips to remove by home zone. Replacement commutes cover cars to the boundary. Transit commutes to outside jobs remain unmodeled.",
        "Students attend school inside the region. The model estimates residents' share of non-work vehicle trips across the boundary and removes up to that many internal trips from road loading. Their actual destinations outside the region are unknown.",
        if hybrid {
            "The model estimates hybrid work frequency using MWCOG coefficients. The local ACS work-from-home target does not measure how often other workers telecommute."
        } else {
            "Work from home covers whole days. Hybrid work frequency is off."
        },
        "Drive access to transit uses a free-flow road skim in every period. The model assumes parking at premium-route stations, uses OpenStreetMap park-and-ride lots and omits kiss-and-ride service.",
        "Taxi and ride-hail trips appear in resident trip choices. The donor model excludes them from its road matrices.",
        "Road mileage excludes travel within a zone and along zone connectors. Trip-table mileage uses free-flow path lengths before boundary adjustments. The two totals cover different trips.",
        if adjusted {
            "This model remains uncalibrated. Selected constants and distance terms were adjusted against local targets. Matching those targets does not independently validate the results."
        } else {
            "This model is uncalibrated. Travel choices use borrowed coefficients from MTC Travel Model One in the San Francisco Bay Area and the listed model options."
        },
    ]
}

/// Mode groups for shares.
pub fn mode_group(mode: &str) -> &'static str {
    match mode {
        "DRIVEALONEFREE" | "DRIVEALONEPAY" => "drive_alone",
        "SHARED2FREE" | "SHARED2PAY" | "SHARED3FREE" | "SHARED3PAY" => "shared_ride",
        "WALK" => "walk",
        "BIKE" => "bike",
        "TAXI" | "TNC_SINGLE" | "TNC_SHARED" => "ride_hail",
        m if m.starts_with("WALK_") || m.starts_with("DRIVE_") => "transit",
        _ => "other",
    }
}

pub const GROUPS: [&str; 6] = [
    "drive_alone",
    "shared_ride",
    "walk",
    "bike",
    "transit",
    "ride_hail",
];

/// The saved mode tables are sparse. A missing transit group means zero
/// only when the detailed person trips account for the full denominator
/// and reproduce the reported groups. Rebuild in the writer's mode order.
pub fn transit_share(summary: &serde_json::Value) -> Option<f64> {
    let total = summary["totals"]["person_trips"].as_f64()?;
    if !total.is_finite() || total <= 0. || total.fract() != 0. {
        return None;
    }
    let modes = &summary["mode_shares"];
    let counts = modes["person_trips_by_mode"].as_object()?;
    let saved = modes["person_trips"].as_object()?;
    let mut sum = 0.;
    let mut rebuilt = BTreeMap::new();
    for (mode, count) in counts.iter().collect::<BTreeMap<_, _>>() {
        let group = mode_group(mode);
        let n = count.as_f64()?;
        if group == "other" || !n.is_finite() || n < 0. || n.fract() != 0. {
            return None;
        }
        sum += n;
        *rebuilt.entry(group).or_insert(0.) += n / total;
    }
    if sum != total
        || saved.len() != rebuilt.len()
        || rebuilt
            .iter()
            .any(|(group, n)| saved.get(*group).and_then(|v| v.as_f64()) != Some(*n))
    {
        return None;
    }
    Some(rebuilt.get("transit").copied().unwrap_or(0.))
}

/// Vehicles per person trip by mode (the pack's trip-matrix occupancies).
pub(crate) fn vehicles_per_trip(mode: &str) -> f64 {
    match mode {
        "DRIVEALONEFREE" | "DRIVEALONEPAY" => 1.0,
        "SHARED2FREE" | "SHARED2PAY" => 1.0 / 2.0,
        "SHARED3FREE" | "SHARED3PAY" => 1.0 / 3.33,
        _ => 0.0,
    }
}

/// Figures from the final tables.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResultStats {
    pub households: usize,
    pub persons: usize,
    pub workers: usize,
    pub workers_placed: usize,
    /// Workers who work from home on the model day.
    #[serde(default)]
    pub workers_at_home: usize,
    pub students: usize,
    pub students_placed: usize,
    pub vehicles_per_household: f64,
    pub tour_records: usize,
    /// Tours counted once per participant.
    pub person_tours: f64,
    pub trip_records: usize,
    /// Trips counted once per participant.
    pub person_trips: f64,
    pub person_trips_by_mode: BTreeMap<String, f64>,
    pub person_trip_shares: BTreeMap<String, f64>,
    pub person_tour_shares: BTreeMap<String, f64>,
    pub trips_by_purpose: BTreeMap<String, f64>,
    /// Mean free-flow car distance of a person trip, miles.
    pub average_trip_miles: f64,
    /// Auto vehicle miles from trips and the pack's occupancies.
    pub vehicle_miles_from_trips: f64,
    pub ride_hail_person_trips: f64,
    /// Auto vehicle trips from trips and the pack's occupancies.
    #[serde(default)]
    pub vehicle_trips: f64,
    /// Of them, vehicle trips that start and end in the same zone. They
    /// load no link.
    #[serde(default)]
    pub intrazonal_vehicle_trips: f64,
    /// Workers by telecommute frequency, when the run's persons have the
    /// column (telecommute frequency on, see [`crate::options`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workers_by_telecommute: BTreeMap<String, usize>,
    /// Of them, workers with a work tour on the modeled day.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub work_tours_by_telecommute: BTreeMap<String, usize>,
    /// The fleet and vehicle miles by fuel, when the run has a vehicles
    /// table (the vehicles option, see [`crate::vehicles`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicles: Option<crate::vehicles::VehicleStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub school_escorting: Option<crate::school_escorting::EscortStats>,
}

/// Whether a file of the run folder (path relative to it, forward slashes)
/// is covered by `results_sha256`: what the model was given and what it
/// produced. Left out are the resume folder, the manifest itself, the three
/// files that depend on the clock, the machine, or when and how the data
/// was downloaded, and the reality check, which depends on observed data
/// that no model input reads (see [`crate::check`]).
pub fn in_results_hash(rel: &str) -> bool {
    rel.starts_with("inputs/")
        || rel.starts_with("results/")
        || matches!(rel, "run.json" | "summary.json" | "README.txt")
}

/// Enumerate only model files. Saving an image or adding a planner's notes
/// must not change the signature when observed comparisons are refreshed.
/// Keep the original directory walk order so earlier runs still compare.
pub(crate) fn manifest_paths(root: &std::path::Path) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for name in [
        "README.txt",
        "inputs",
        "notices.json",
        "provenance.json",
        crate::check::CHECK_FILE,
        "results",
        "run.json",
        "summary.json",
        "timings.json",
    ] {
        let path = root.join(name);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(RunError::io(&path, e)),
        };
        crate::context::check_member(root, &path, &meta)?;
        if matches!(name, "inputs" | "results") && meta.is_dir() {
            list_files(root, &path, &mut files)?;
        } else if meta.is_file() && !matches!(name, "inputs" | "results") {
            files.push(name.to_owned());
        } else {
            return Err(RunError::Usage(format!(
                "Unexpected file type for {name} in the run folder."
            )));
        }
    }
    Ok(files)
}

/// Members of `run.json` the results hash leaves out: the build identity
/// and the run key, which includes it. Both name the code, not the results.
pub const RUN_JSON_UNHASHED: [&str; 2] = ["build", "run_key"];

/// The key of a top-level member of JSON text printed by serde_json's
/// pretty printer (two spaces, then the quoted key), if the line opens one.
pub(crate) fn member_key(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("  \"")?;
    rest.split_once("\": ").map(|(k, _)| k)
}

/// JSON text, as serde_json's pretty printer writes an object, with one
/// top-level member removed. Text with no such member comes back
/// unchanged. The member is cut out as text, so the rest of the file is the
/// same bytes: reading the file as numbers and writing it again could
/// change the last digit of a float.
pub fn without_member(text: &str, key: &str) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let Some(i) = lines.iter().position(|l| member_key(l) == Some(key)) else {
        return text.to_string();
    };
    let opens = lines[i].ends_with('{') || lines[i].ends_with('[');
    let j = if opens {
        match lines[i + 1..]
            .iter()
            .position(|l| matches!(*l, "  }" | "  }," | "  ]" | "  ],"))
        {
            Some(k) => i + 1 + k,
            None => return text.to_string(),
        }
    } else {
        i
    };
    let last_member = !lines[j].ends_with(',');
    lines.drain(i..=j);
    let mut owned: Vec<String> = lines.into_iter().map(str::to_string).collect();
    if last_member && i > 0 {
        // The member before it is now the last and loses its comma.
        if let Some(prev) = owned.get_mut(i - 1)
            && prev.ends_with(',')
        {
            prev.pop();
        }
    }
    owned.join("\n")
}

/// `run.json` text as the results hash covers it: without the build
/// identity and the run key ([`RUN_JSON_UNHASHED`]).
pub fn run_json_without_build(text: &str) -> String {
    RUN_JSON_UNHASHED
        .iter()
        .fold(text.to_string(), |t, key| without_member(&t, key))
}

/// The checksum of a file as the results hash counts it, when that is not
/// the file's own: `summary.json` is counted without its reality check
/// digest, and `run.json` without its build identity. Returns the manifest
/// field that records it and the checksum; `None` for every other file,
/// whose own checksum `sha256` counts. The text is read only for those two.
fn hashed_sha256(
    rel: &str,
    path: &std::path::Path,
    sha256: &str,
) -> Result<Option<(&'static str, String)>> {
    let (field, strip): (&'static str, fn(&str) -> String) = match rel {
        "summary.json" => (
            "sha256_without_reality_check",
            crate::check::summary_without_digest,
        ),
        "run.json" => ("sha256_without_build", run_json_without_build),
        _ => return Ok(None),
    };
    let text = std::fs::read_to_string(path).map_err(|e| RunError::io(path, e))?;
    let hashed = tm_data::sha256::sha256_hex(strip(&text).as_bytes());
    Ok((hashed != sha256).then_some((field, hashed)))
}

/// Every change the run made to the donor model or its settings, for
/// `summary.json`: the changes every run makes, students recoded in this
/// run (segment, persons), and the settings the run changed from the pack.
pub fn donor_changes(
    acs_year: u16,
    students_recoded: &[(String, usize)],
    settings_changed: &[String],
    models_skipped: &[(String, usize)],
) -> Vec<String> {
    let mut changes = vec![
        "County constants off: every zone's county code (land_use COUNTY) is its five-digit FIPS code, outside the Bay Area codes 1 to 9 that switch on the donor's county constants in auto ownership and free parking.".to_string(),
        format!(
            "Dollars converted: household incomes from ACS {acs_year} dollars to year-2000 dollars with CPI-U (see the population notices); transit fares from the feeds taken as 2025 dollars and converted with CPI-U 2000 over 2025."
        ),
        "Parking cost zero, topology flat, and developed acres estimated from census blocks (see the land-use notices).".to_string(),
        "Road skims: no toll roads and no carpool lanes, so the pay-toll modes are never available and HOV skims equal drive-alone skims.".to_string(),
        "Walk distance to transit: land_use.access_dist_transit holds each zone's walking distance to its nearest stop, which the donor's tour mode choice reads in place of its 1/3-mile default.".to_string(),
    ];
    for (segment, persons) in students_recoded {
        changes.push(crate::seams::recode_change(segment, *persons));
    }
    changes.push(format!(
        "{} In the iteration reported: {}.",
        crate::demand::SKIPPED_MODELS_CHANGE,
        if models_skipped.is_empty() {
            "no model was skipped".to_string()
        } else {
            models_skipped
                .iter()
                .map(|(m, n)| format!("{m} was skipped in {n} batch(es)"))
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    changes.extend(settings_changed.iter().cloned());
    changes
}

pub(crate) fn col_i64(t: &Table, c: &str) -> Result<Vec<i64>> {
    t.column(c).ok().and_then(Column::to_i64).ok_or_else(|| {
        RunError::stage(
            Stage::FeedbackLoop,
            format!("{}.{c} is missing or not whole numbers", t.name()),
        )
    })
}

pub(crate) fn col_f64(t: &Table, c: &str) -> Result<Vec<f64>> {
    t.column(c).ok().and_then(Column::to_f64).ok_or_else(|| {
        RunError::stage(
            Stage::FeedbackLoop,
            format!("{}.{c} is missing or not numeric", t.name()),
        )
    })
}

fn col_text(t: &Table, c: &str) -> Result<Vec<String>> {
    let col = t
        .column(c)
        .map_err(|e| RunError::stage(Stage::FeedbackLoop, format!("{}.{c}: {e}", t.name())))?;
    Ok((0..col.len())
        .map(|r| crate::tables::cell(col, r))
        .collect())
}

fn col_bool(t: &Table, c: &str) -> Result<Vec<bool>> {
    match t.column(c) {
        Ok(Column::Bool(v)) => Ok(v.clone()),
        Ok(other) => Ok(other
            .to_i64()
            .unwrap_or_default()
            .iter()
            .map(|x| *x != 0)
            .collect()),
        Err(e) => Err(RunError::stage(
            Stage::FeedbackLoop,
            format!("{}.{c}: {e}", t.name()),
        )),
    }
}

pub(crate) fn find<'t>(tables: &'t [Table], name: &str) -> Result<&'t Table> {
    tables
        .iter()
        .find(|t| t.name() == name)
        .ok_or_else(|| RunError::stage(Stage::FeedbackLoop, format!("no {name} table")))
}

/// Writes `results/` tables and the zone summary from the last iteration's
/// tables, and returns the figures the summary needs.
pub fn write_result_tables(
    ctx: &mut RunContext<'_>,
    st: &RegionState,
    skims: &SkimSet,
    tables: &[Table],
) -> Result<ResultStats> {
    let status = ctx.model_status.clone();
    for t in tables {
        if t.name() == "land_use" {
            continue;
        }
        let csv = if t.name() == "vehicles" {
            let v = crate::vehicles::results_table(t)
                .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?;
            table_csv(&v, &status)
        } else {
            table_csv(t, &status)
        };
        write_file(&ctx.paths.results.join(format!("{}.csv", t.name())), csv)?;
    }
    let hh = find(tables, "households")?;
    let pp = find(tables, "persons")?;
    let tours = find(tables, "tours")?;
    let trips = find(tables, "trips")?;
    let z = skims.zones();
    let zi = |id: i64| (id as usize).checked_sub(1).filter(|&i| i < z);

    let mut s = ResultStats {
        households: hh.len(),
        persons: pp.len(),
        tour_records: tours.len(),
        trip_records: trips.len(),
        ..ResultStats::default()
    };
    let autos = col_f64(hh, "auto_ownership")?;
    let hh_zone = col_i64(hh, "home_zone_id")?;
    s.vehicles_per_household = autos.iter().sum::<f64>() / autos.len().max(1) as f64;

    let work = col_i64(pp, "workplace_zone_id")?;
    let school = col_i64(pp, "school_zone_id")?;
    let is_worker = col_bool(pp, "is_worker")?;
    let is_student = col_bool(pp, "is_student")?;
    let p_home = col_i64(pp, "home_zone_id")?;
    s.workers = is_worker.iter().filter(|b| **b).count();
    s.workers_placed = work.iter().filter(|w| **w > 0).count();
    if pp.has("work_from_home") {
        let home = col_bool(pp, "work_from_home")?;
        s.workers_at_home = home
            .iter()
            .zip(&is_worker)
            .filter(|(h, w)| **h && **w)
            .count();
    }
    s.students = is_student.iter().filter(|b| **b).count();
    s.students_placed = school.iter().filter(|w| **w > 0).count();
    if pp.has(tm_abm::steps::telecommute_frequency::COLUMN) {
        let freq = col_text(pp, tm_abm::steps::telecommute_frequency::COLUMN)?;
        let with_work: std::collections::BTreeSet<i64> = col_text(tours, "tour_type")?
            .iter()
            .zip(col_i64(tours, "person_id")?)
            .filter(|(t, _)| t.as_str() == "work")
            .map(|(_, p)| p)
            .collect();
        for ((f, w), id) in freq.iter().zip(&is_worker).zip(pp.index()) {
            if !*w {
                continue;
            }
            *s.workers_by_telecommute.entry(f.clone()).or_default() += 1;
            let tours = s.work_tours_by_telecommute.entry(f.clone()).or_default();
            if with_work.contains(id) {
                *tours += 1;
            }
        }
    }

    // Tours: participants by tour ID.
    let tour_ids = tours.index().to_vec();
    let parts = col_f64(tours, "number_of_participants")?;
    let tour_modes = col_text(tours, "tour_mode")?;
    let mut by_tour: BTreeMap<i64, f64> = BTreeMap::new();
    let mut tour_share: BTreeMap<String, f64> = BTreeMap::new();
    for (k, id) in tour_ids.iter().enumerate() {
        by_tour.insert(*id, parts[k]);
        s.person_tours += parts[k];
        *tour_share
            .entry(mode_group(&tour_modes[k]).into())
            .or_default() += parts[k];
    }
    for v in tour_share.values_mut() {
        *v /= s.person_tours.max(1.0);
    }
    s.person_tour_shares = tour_share;

    // Household vehicles: the fleet, and each tour's fuel for vehicle
    // miles by fuel.
    let vehicle_err = |e: String| RunError::stage(Stage::FeedbackLoop, e);
    let mut fleet = match tables.iter().find(|t| t.name() == "vehicles") {
        Some(v) => Some(crate::vehicles::fleet(v).map_err(vehicle_err)?),
        None => None,
    };
    let tour_fuel = match fleet {
        Some(_) => Some(crate::vehicles::tour_fuels(tours).map_err(vehicle_err)?),
        None => None,
    };

    // Trips.
    let t_tour = col_i64(trips, "tour_id")?;
    let o = col_i64(trips, "origin")?;
    let d = col_i64(trips, "destination")?;
    let mode = col_text(trips, "trip_mode")?;
    let purpose = col_text(trips, "purpose")?;
    // Zone tallies.
    let mut produced = vec![0.0; z];
    let mut attracted = vec![0.0; z];
    let mut miles_from = vec![0.0; z];
    let mut group_from = vec![[0.0; 6]; z];
    let mut dist_sum = 0.0;
    for r in 0..trips.len() {
        let w = by_tour.get(&t_tour[r]).copied().unwrap_or(1.0);
        let (Some(oi), Some(di)) = (zi(o[r]), zi(d[r])) else {
            return Err(RunError::stage(
                Stage::FeedbackLoop,
                format!(
                    "trip {} has zones {} to {}, outside 1 to {z}",
                    trips.index()[r],
                    o[r],
                    d[r]
                ),
            ));
        };
        let dist = skims.dist[oi * z + di];
        s.person_trips += w;
        dist_sum += w * dist;
        *s.person_trips_by_mode.entry(mode[r].clone()).or_default() += w;
        *s.trips_by_purpose.entry(purpose[r].clone()).or_default() += w;
        let vehicles = w * vehicles_per_trip(&mode[r]);
        s.vehicle_miles_from_trips += vehicles * dist;
        s.vehicle_trips += vehicles;
        if oi == di {
            s.intrazonal_vehicle_trips += vehicles;
        }
        if let (Some(f), Some(tf)) = (fleet.as_mut(), tour_fuel.as_ref())
            && vehicles > 0.0
        {
            let fuel = tf.get(&t_tour[r]).ok_or_else(|| {
                RunError::stage(
                    Stage::FeedbackLoop,
                    format!(
                        "trip {} names tour {}, which the tours table lacks",
                        trips.index()[r],
                        t_tour[r]
                    ),
                )
            })?;
            *f.vehicle_miles_by_fuel.entry(fuel.clone()).or_default() += vehicles * dist;
            *f.vehicle_trips_by_fuel.entry(fuel.clone()).or_default() += vehicles;
        }
        produced[oi] += w;
        attracted[di] += w;
        miles_from[oi] += w * dist;
        let g = mode_group(&mode[r]);
        if g == "ride_hail" {
            s.ride_hail_person_trips += w;
        }
        if let Some(gi) = GROUPS.iter().position(|x| *x == g) {
            group_from[oi][gi] += w;
        }
    }
    s.average_trip_miles = dist_sum / s.person_trips.max(1.0);
    s.vehicles = fleet;
    if ctx.opts.school_escorting {
        let bundles = find(tables, "escort_bundles")?;
        s.school_escorting = Some(
            crate::school_escorting::summarize(bundles)
                .map_err(|e| RunError::stage(Stage::FeedbackLoop, e))?,
        );
    }
    let mut shares = BTreeMap::new();
    for (m, v) in &s.person_trips_by_mode {
        *shares.entry(mode_group(m).to_string()).or_insert(0.0) += v / s.person_trips.max(1.0);
    }
    s.person_trip_shares = shares;

    // Zone summary.
    let lu = st.land_use();
    let mut hh_n = vec![0usize; z];
    let mut veh = vec![0.0; z];
    for (k, &h) in hh_zone.iter().enumerate() {
        if let Some(i) = zi(h) {
            hh_n[i] += 1;
            veh[i] += autos[k];
        }
    }
    let mut pers = vec![0usize; z];
    let mut res_workers = vec![0usize; z];
    let mut placed = vec![0usize; z];
    let mut studs = vec![0usize; z];
    for k in 0..pp.len() {
        if let Some(i) = zi(p_home[k]) {
            pers[i] += 1;
            // Every worker living here, at home on the model day or not.
            if is_worker[k] {
                res_workers[i] += 1;
            }
        }
        if let Some(i) = zi(work[k]) {
            placed[i] += 1;
        }
        if let Some(i) = zi(school[k]) {
            studs[i] += 1;
        }
    }
    let mut header = vec![
        "zone_id",
        "geoid",
        "area_type",
        "households",
        "persons",
        "vehicles_per_household",
        "resident_workers",
        "jobs",
        "workers_placed",
        "jobs_minus_workers_placed",
        "students_placed",
        "trips_produced",
        "trips_attracted",
        "average_trip_miles",
    ];
    let share_names: Vec<String> = GROUPS.iter().map(|g| format!("share_{g}")).collect();
    header.extend(share_names.iter().map(String::as_str));
    header.push("model_status");
    let mut out = CsvOut::new(&header);
    for i in 0..z {
        let r = &lu.rows[i];
        let mut row = vec![
            (i + 1).to_string(),
            st.zones().zones[i].geoid.clone(),
            r.area_type.to_string(),
            hh_n[i].to_string(),
            pers[i].to_string(),
            float(if hh_n[i] > 0 {
                veh[i] / hh_n[i] as f64
            } else {
                f64::NAN
            }),
            res_workers[i].to_string(),
            r.TOTEMP.to_string(),
            placed[i].to_string(),
            (r.TOTEMP - placed[i] as i64).to_string(),
            studs[i].to_string(),
            float(produced[i]),
            float(attracted[i]),
            float(if produced[i] > 0.0 {
                miles_from[i] / produced[i]
            } else {
                f64::NAN
            }),
        ];
        for g in 0..GROUPS.len() {
            row.push(float(if produced[i] > 0.0 {
                group_from[i][g] / produced[i]
            } else {
                f64::NAN
            }));
        }
        row.push(status.clone());
        out.row(&row);
    }
    write_file(&ctx.paths.results.join("zone_summary.csv"), out.finish())?;
    Ok(s)
}

/// One link's results, for the highest-volume list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopLink {
    pub link_id: i64,
    pub name: String,
    pub route: String,
    pub class: String,
    pub daily_volume: f64,
    pub max_volume_to_capacity: f64,
}

struct LinkFigures {
    daily: Vec<f64>,
    vmt_all: f64,
    vmt_inside: f64,
    /// Resident vehicles on inside links, including boundary crossings.
    vmt_inside_residents: f64,
    vmt_inside_park_ride: f64,
    max_voc: Vec<f64>,
    top: Vec<TopLink>,
    voc_by_period: Vec<(String, f64, f64)>,
}

fn link_files(ctx: &RunContext<'_>, st: &RegionState) -> Result<LinkFigures> {
    let status = ctx.model_status.clone();
    let net = st.network();
    let edge_links = st
        .external
        .as_ref()
        .map_or(&[][..], |e| e.usable_edge_links.as_slice());
    let fb = st.feedback.as_ref().expect("the loop ran");
    let n = net.car.links.len();
    let times = crate::assign::period_link_times(net, &fb.volumes)
        .map_err(|e| RunError::stage(Stage::WriteOutputs, e))?;
    let mut header: Vec<String> = [
        "link_id",
        "a_node",
        "b_node",
        "two_way",
        "name",
        "ref",
        "class",
        "highway",
        "length_mi",
        "inside_region",
        "assignable",
        "area_type",
        "lanes_ab",
        "lanes_ba",
        "capacity_vph_ab",
        "capacity_vph_ba",
        "free_flow_min_ab",
        "free_flow_min_ba",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for p in PERIODS {
        for f in [
            "volume_ab",
            "volume_ba",
            "voc_ab",
            "voc_ba",
            "time_min_ab",
            "time_min_ba",
        ] {
            header.push(format!("{f}_{p}"));
        }
    }
    let nclass = fb.volumes.first().map_or(0, |v| v.ab.len());
    let mut names = crate::assign::all_class_names();
    names.push(crate::drive_access::CLASS);
    let class_names: Vec<_> = names.into_iter().take(nclass).collect();
    if class_names.len() != nclass {
        return Err(RunError::stage(
            Stage::WriteOutputs,
            "unknown road assignment class",
        ));
    }
    for c in &class_names {
        header.push(format!("daily_{c}"));
    }
    header.extend(
        [
            "daily_ab",
            "daily_ba",
            "daily_total",
            "max_voc",
            "model_status",
        ]
        .map(String::from),
    );
    let hrefs: Vec<&str> = header.iter().map(String::as_str).collect();
    let mut out = CsvOut::new(&hrefs);
    let mut figs = LinkFigures {
        daily: vec![0.0; n],
        vmt_all: 0.0,
        vmt_inside: 0.0,
        vmt_inside_residents: 0.0,
        vmt_inside_park_ride: 0.0,
        max_voc: vec![0.0; n],
        top: Vec::new(),
        voc_by_period: Vec::new(),
    };
    let mut features = Vec::with_capacity(n);
    let mut over_lane_mi = vec![0.0; PERIODS.len()];
    let mut lane_mi = 0.0;
    let mut period_max = vec![0.0f64; PERIODS.len()];
    for (l, link) in net.car.links.iter().enumerate() {
        let assignable = crate::external::assignable(link, edge_links);
        let ab = &link.ab;
        let ba = link.ba.as_ref();
        let mut row: Vec<String> = vec![
            link.id.to_string(),
            link.a_node.to_string(),
            link.b_node.to_string(),
            link.two_way().to_string(),
            link.name.clone().unwrap_or_default(),
            link.route_ref.clone().unwrap_or_default(),
            link.class.label().into(),
            link.highway.clone(),
            link.length_mi.to_string(),
            link.inside_region.to_string(),
            assignable.to_string(),
            link.area_type.label().into(),
            ab.lanes.to_string(),
            ba.map(|d| d.lanes.to_string()).unwrap_or_default(),
            ab.capacity_vph.to_string(),
            ba.map(|d| d.capacity_vph.to_string()).unwrap_or_default(),
            ab.time_min.to_string(),
            ba.map(|d| d.time_min.to_string()).unwrap_or_default(),
        ];
        let (mut dab, mut dba) = (0.0, 0.0);
        let mut by_class = vec![0.0; nclass];
        let mut maxv: f64 = 0.0;
        let mut props = serde_json::Map::new();
        for (p, pname) in PERIODS.iter().enumerate() {
            let v = &fb.volumes[p];
            let (va, vb) = (v.total_ab(l), v.total_ba(l));
            for c in 0..nclass {
                by_class[c] += v.ab[c][l] + v.ba[c][l];
            }
            // Volume over capacity in passenger car equivalents, as the
            // assignment loads it; volumes are vehicles.
            let cap = crate::assign::CAPACITY_HOURS[p];
            let voc_a = v.pce_ab(l) / (ab.capacity_vph * cap);
            let voc_b = ba.map(|d| v.pce_ba(l) / (d.capacity_vph * cap));
            maxv = maxv.max(voc_a).max(voc_b.unwrap_or(0.0));
            period_max[p] = period_max[p].max(voc_a).max(voc_b.unwrap_or(0.0));
            if link.inside_region {
                if voc_a > 1.0 {
                    over_lane_mi[p] += ab.lanes * link.length_mi;
                }
                if let (Some(vb), Some(d)) = (voc_b, ba)
                    && vb > 1.0
                {
                    over_lane_mi[p] += d.lanes * link.length_mi;
                }
            }
            dab += va;
            dba += vb;
            row.push(va.to_string());
            row.push(if ba.is_some() {
                vb.to_string()
            } else {
                String::new()
            });
            row.push(voc_a.to_string());
            row.push(voc_b.map(|x| x.to_string()).unwrap_or_default());
            row.push(times[p].ab_min[l].to_string());
            row.push(if ba.is_some() {
                times[p].ba_min[l].to_string()
            } else {
                String::new()
            });
            // Classify the same values as the CSV. Rounding here makes lightly
            // used links look empty and can put a link over a class break.
            props.insert(format!("volume_{pname}"), serde_json::json!(va + vb));
            props.insert(
                format!("voc_{pname}"),
                serde_json::json!(voc_a.max(voc_b.unwrap_or(0.0))),
            );
        }
        if link.inside_region {
            lane_mi += link.total_lanes() * link.length_mi;
        }
        let residents = resident_vehicles(&by_class);
        let park_ride = park_ride_vehicles(&by_class);
        for c in by_class {
            row.push(c.to_string());
        }
        let total = dab + dba;
        if !assignable && total > 0.0 {
            return Err(RunError::stage(
                Stage::WriteOutputs,
                format!(
                    "Link {} carried {total} vehicles but is marked outside the assignment network.",
                    link.id
                ),
            ));
        }
        row.push(dab.to_string());
        row.push(if ba.is_some() {
            dba.to_string()
        } else {
            String::new()
        });
        row.push(total.to_string());
        row.push(maxv.to_string());
        row.push(status.clone());
        out.row(&row);
        figs.daily[l] = total;
        figs.max_voc[l] = maxv;
        figs.vmt_all += total * link.length_mi;
        if link.inside_region {
            figs.vmt_inside += total * link.length_mi;
            figs.vmt_inside_residents += residents * link.length_mi;
            figs.vmt_inside_park_ride += park_ride * link.length_mi;
        }
        props.insert("link_id".into(), serde_json::json!(link.id));
        props.insert("a_node".into(), serde_json::json!(link.a_node));
        props.insert("b_node".into(), serde_json::json!(link.b_node));
        props.insert(
            "inside_region".into(),
            serde_json::json!(link.inside_region),
        );
        props.insert("assignable".into(), serde_json::json!(assignable));
        props.insert("osm_way_ids".into(), serde_json::json!(link.osm_way_ids));
        props.insert(
            "name".into(),
            serde_json::json!(link.name.as_deref().unwrap_or_default()),
        );
        props.insert("class".into(), serde_json::json!(link.class.label()));
        props.insert(
            "ref".into(),
            serde_json::json!(link.route_ref.as_deref().unwrap_or_default()),
        );
        // An unused reverse direction and a one-way link can both have zero BA flow.
        props.insert("two_way".into(), serde_json::json!(link.two_way()));
        props.insert("lanes".into(), serde_json::json!(link.total_lanes()));
        props.insert("daily_volume".into(), serde_json::json!(total));
        props.insert("daily_ab".into(), serde_json::json!(dab));
        props.insert("daily_ba".into(), serde_json::json!(dba));
        props.insert("max_voc".into(), serde_json::json!(maxv));
        props.insert("model_status".into(), serde_json::json!(ctx.model_status));
        let coords: Vec<[f64; 2]> = link
            .geometry
            .iter()
            .map(|p| [round7(p.lon), round7(p.lat)])
            .collect();
        features.push(serde_json::json!({
            "type": "Feature",
            "properties": props,
            "geometry": {"type": "LineString", "coordinates": coords},
        }));
    }
    write_file(&ctx.paths.results.join("link_volumes.csv"), out.finish())?;
    let gj = serde_json::json!({
        "type": "FeatureCollection",
        "model_status": ctx.model_status,
        "attribution": net.osm_attribution,
        "license": net.osm_license,
        "unrounded_traffic": true,
        "features": features,
    });
    write_file(
        &ctx.paths.results.join("link_volumes.geojson"),
        serde_json::to_string(&gj).map_err(|e| RunError::stage(Stage::WriteOutputs, e))?,
    )?;
    for (p, pname) in PERIODS.iter().enumerate() {
        figs.voc_by_period.push((
            (*pname).to_string(),
            period_max[p],
            if lane_mi > 0.0 {
                over_lane_mi[p] / lane_mi
            } else {
                0.0
            },
        ));
    }
    // Highest daily volumes: one entry per named road (or link).
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| figs.daily[b].total_cmp(&figs.daily[a]).then(a.cmp(&b)));
    let mut seen = std::collections::BTreeSet::new();
    for l in order {
        let link = &net.car.links[l];
        if !link.inside_region {
            continue;
        }
        let key = link
            .route_ref
            .clone()
            .or(link.name.clone())
            .unwrap_or_else(|| format!("link {}", link.id));
        if !seen.insert(key) {
            continue;
        }
        figs.top.push(TopLink {
            link_id: link.id,
            name: link.name.clone().unwrap_or_default(),
            route: link.route_ref.clone().unwrap_or_default(),
            class: link.class.label().into(),
            daily_volume: figs.daily[l],
            max_volume_to_capacity: figs.max_voc[l],
        });
        if figs.top.len() == 15 {
            break;
        }
    }
    Ok(figs)
}

/// Resident mileage includes the inside portions of residents' trips to
/// and from the boundary. Through and incoming cars remain separate.
pub(crate) fn resident_vehicles(by_class: &[f64]) -> f64 {
    let internal = crate::assign::CLASSES.len();
    let crossing = internal + crate::external::RESIDENT_EXTERNAL;
    by_class.iter().take(internal).sum::<f64>()
        + by_class.get(crossing).copied().unwrap_or_default()
        + park_ride_vehicles(by_class)
}

fn park_ride_vehicles(by_class: &[f64]) -> f64 {
    let index = crate::assign::CLASSES.len() + crate::external::CLASSES.len();
    by_class.get(index).copied().unwrap_or_default()
}

fn round7(x: f64) -> f64 {
    (x * 1e7).round() / 1e7
}

/// `notices.json`: the notices with their counts.
pub fn notices_json(unique: &[crate::RunNotice], status: &str) -> serde_json::Value {
    serde_json::json!({
        "model_status": status,
        "count": unique.len(),
        "warnings": unique.iter().filter(|n| n.severity == crate::Severity::Warning).count(),
        "needing_verification": unique.iter().filter(|n| n.needs_verification()).count(),
        "notices": unique,
    })
}

/// `provenance.json`: the provenance ledger with what varies between runs
/// on one cache (which files this run downloaded) left out.
pub fn provenance_json(ledger: &tm_data::Ledger, status: &str) -> serde_json::Value {
    let mut v = serde_json::to_value(ledger).expect("ledger serializes");
    if let Some(recs) = v.get_mut("records").and_then(|r| r.as_array_mut()) {
        for r in recs {
            if let Some(o) = r.as_object_mut() {
                o.remove("cache_status");
            }
        }
    }
    serde_json::json!({
        "model_status": status,
        "about": "Every public dataset this run read: source, year, retrieval date, size, SHA-256, license, and required attribution.",
        "ledger": v,
    })
}

pub fn outputs_stage(ctx: &mut RunContext<'_>, st: &mut RegionState) -> Result<()> {
    let stage = Stage::WriteOutputs;
    let figs = link_files(ctx, st)?;
    // Transit trips on the skims' own paths, before the reality check,
    // which compares the boardings with NTD.
    let transit = crate::transit::assign_step(ctx, st)?;
    // The reality check: the model beside observed data. It writes its own
    // file and raises its notices here, before the notices are gathered,
    // and its digest goes into summary.json below.
    let check = crate::check::check_step(ctx, st)?;
    let fb = st.feedback.as_ref().expect("the loop ran");
    let stats = fb
        .stats
        .clone()
        .ok_or_else(|| RunError::stage(stage, "the loop left no result figures"))?;
    let pop = st.population.as_ref().expect("population");
    let facts = st.region_facts.clone().unwrap_or_default();
    let lu = st.land_use();
    let last = fb.iterations.last().expect("an iteration");
    let persons = stats.persons.max(1) as f64;
    let vt: Vec<serde_json::Value> = last
        .assignment
        .iter()
        .map(|a| {
            serde_json::json!({
                "period": a.period,
                "vehicle_trips": a.vehicle_trips,
                "intrazonal_vehicle_trips": a.intrazonal_vehicle_trips,
            })
        })
        .collect();

    // What the run changed in the donor model.
    let settings_changed: Vec<String> = ctx
        .notices
        .items
        .iter()
        .filter(|n| n.topic == "donor-settings")
        .map(|n| n.message.clone())
        .collect();
    let mut changes = donor_changes(
        pop.acs_year,
        &st.students_recoded,
        &settings_changed,
        &last.batching.models_without_choosers,
    );
    if let Some(a) = &fb.adjustment {
        changes.push(crate::adjust::change_text(a));
    }
    changes.extend(crate::options::change_texts(ctx.opts));

    // Vehicle trips that load no link.
    let intrazonal_share = if stats.vehicle_trips > 0.0 {
        stats.intrazonal_vehicle_trips / stats.vehicle_trips
    } else {
        0.0
    };
    ctx.info(
        "intrazonal",
        format!(
            "{:.1} percent of resident vehicle trips ({:.0} of {:.0}) start and end in one zone before boundary adjustments. Assigned miles for all traffic ({:.0}) exclude those trips and zone connectors. Miles from the resident trip table ({:.0}) include estimated travel within zones and connectors, before boundary adjustments.",
            100.0 * intrazonal_share,
            stats.intrazonal_vehicle_trips,
            stats.vehicle_trips,
            figs.vmt_all,
            stats.vehicle_miles_from_trips
        ),
    );

    let mut external = external_summary(st, last);
    if let Some(e) = &st.external {
        if external.is_null() {
            return Err(RunError::stage(
                stage,
                "The final iteration lacks a station demand record.",
            ));
        }
        external["crossing_audit"] = crate::external::audit::write(ctx, e, fb, &figs.daily)?;
    }
    let unique = unique_notices(&ctx.notices.items);
    let mut totals = serde_json::json!({
        "households_simulated": stats.households,
        "persons_simulated": stats.persons,
        "workers": stats.workers,
        "workers_placed_in_region": stats.workers_placed,
        "workers_at_home": stats.workers_at_home,
        "jobs_in_region_lodes": facts.jobs,
        "students": stats.students,
        "students_placed_in_region": stats.students_placed,
        "vehicles_per_household": stats.vehicles_per_household,
        "tour_records": stats.tour_records,
        "person_tours": stats.person_tours,
        "tours_per_person": stats.person_tours / persons,
        "trip_records": stats.trip_records,
        "person_trips": stats.person_trips,
        "trips_per_person": stats.person_trips / persons,
        "average_trip_miles": stats.average_trip_miles,
        "ride_hail_person_trips_not_assigned": stats.ride_hail_person_trips,
        "vehicle_trips_daily": stats.vehicle_trips,
        "vehicle_trips_intrazonal_not_assigned": stats.intrazonal_vehicle_trips,
        "share_of_vehicle_trips_intrazonal": intrazonal_share,
        "vehicle_trips_by_period": vt,
        "vehicle_miles_daily_assigned_all_links": figs.vmt_all,
        "vehicle_miles_daily_assigned_inside_region": figs.vmt_inside,
        "vehicle_miles_daily_assigned_inside_region_residents": figs.vmt_inside_residents,
        "resident_miles_include_boundary_trips": st.external.is_some(),
        "resident_miles_definition": "Miles on assigned road links inside the region for resident vehicles, including trips to and from the boundary when external travel is available. Excludes trips by incoming workers, through traffic, commercial vehicles and miles beyond the boundary.",
        "vehicle_miles_per_person_inside_region_all_traffic": figs.vmt_inside / persons,
        "vehicle_miles_per_person_inside_region_residents": figs.vmt_inside_residents / persons,
        "vehicle_miles_daily_from_trips": stats.vehicle_miles_from_trips,
    });
    totals["vehicle_trips_daily_definition"] = serde_json::json!(
        "Resident auto trips estimated from the trip table before boundary adjustments. Includes trips within one zone. Excludes taxi, ride-hail and park-and-ride access legs."
    );
    totals["road_demand_vehicle_trips_daily"] =
        serde_json::json!(last.assignment.iter().map(|a| a.vehicle_trips).sum::<f64>());
    totals["road_demand_intrazonal_vehicle_trips"] = serde_json::json!(
        last.assignment
            .iter()
            .map(|a| a.intrazonal_vehicle_trips)
            .sum::<Option<f64>>()
    );
    totals["vehicle_trips_by_period_definition"] = serde_json::json!(
        "All vehicle classes in the last road assignment, after boundary adjustments and including park-and-ride access. The five periods sum to road_demand_vehicle_trips_daily. Trips within one zone are included in demand and put no traffic on road links."
    );
    let mut summary = serde_json::json!({
        "model_status": ctx.model_status,
        "program": {"name": "travel-model", "version": crate::VERSION},
        "region": {
            "name": st.region().name,
            "counties": crate::data::county_codes(&ctx.opts.counties),
            "zones": st.zones().len(),
            "zones_dropped_water_only": st.zones().dropped.len(),
        },
        "seed": ctx.opts.seed,
        "lodes": {
            "employment_job_type": tm_data::lodes::LodesOptions::employment().job_type,
            "employment_states": st.zones().jobs_years,
            "commute_job_type": facts.commute.as_ref().and_then(|c| c.job_type),
            "commute_study_states": facts.commute,
        },
        "not_modeled": model_limits(ctx.opts.telecommute, fb.adjustment.is_some()),
        "changes_to_donor_model": changes,
        "population": {
            "households": pop.households,
            "persons": pop.persons,
            "group_quarters_units": pop.group_quarters_units,
            "acs_year": pop.acs_year,
            "employed_persons": pop.workers,
        },
        "totals": totals,
        "mode_shares": {
            "person_trips": stats.person_trip_shares,
            "person_tours": stats.person_tour_shares,
            "person_trips_by_mode": stats.person_trips_by_mode,
        },
        "trips_by_purpose": stats.trips_by_purpose,
        "external_and_trucks": external,
        "work_from_home": work_from_home_summary(fb, last),
        "transit": transit_summary(transit.as_ref(), st),
        "convergence": {
            "converged": fb.converged,
            "tested": fb.convergence_tested,
            "feedback_stable": last.feedback_stable(ctx.opts.feedback.converge_percent),
            "assignment_converged": last.assignment_converged(),
            "assignment_gap_targets": PERIODS.into_iter().zip(crate::assign::RELATIVE_GAP).collect::<BTreeMap<_, _>>(),
            "threshold_percent": ctx.opts.feedback.converge_percent,
            "measure": "Between two successive full-population iterations, on what each one assigned: the sum of absolute differences in link volumes over the earlier iteration's total, and the same for road skim times at each iteration's own volumes, in percent across the five periods. Warm-up iterations on a sample of households are not measured. All five periods must also meet their relative gap targets in the final iteration.",
            "full_population_iterations_averaged_in_link_volumes": fb.iterations_averaged,
            "iterations": fb.iterations,
        },
        "location_fit": {
            "measure": "After each pass of school and workplace location choice: the share of zone and segment pairs whose choosers are within two standard errors of the target (the random draws alone leave about 95 percent), and the root mean square difference by zone as a percent of the mean zone, beside what the draws alone would leave. For workplaces the zone target is the zone's jobs scaled to the workers placed.",
            "tests": crate::demand::fit_measure_note(&last.shadow_pricing),
            "last_iteration": last.shadow_pricing,
        },
        "roads": {
            "highest_daily_volume": figs.top,
            "capacity_hours_by_period": PERIODS.into_iter().zip(crate::assign::CAPACITY_HOURS).collect::<BTreeMap<_, _>>(),
            "volume_to_capacity_basis": "Each direction uses passenger car equivalents divided by hourly capacity times the modeled hours in that period. Daily volumes count vehicles.",
            "volume_to_capacity_by_period": figs.voc_by_period.iter().map(|(p, mx, sh)| serde_json::json!({
                "period": p,
                "highest": mx,
                "share_of_lane_miles_over_1_inside_region": sh,
            })).collect::<Vec<_>>(),
        },
        "region_facts": facts,
        "land_use": {
            "jobs": lu.rows.iter().map(|r| r.TOTEMP).sum::<i64>(),
            "high_school_enrollment": facts_hs(lu),
            "college_enrollment": lu.rows.iter().map(|r| r.COLLFTE + r.COLLPTE).sum::<f64>(),
            "zones_by_area_type": lu.area_type_counts(),
        },
        "files": {
            "inputs": "inputs/: land_use.csv, households.csv, persons.csv, zones.geojson, zone_centroids.geojson, zone_crosswalk.csv, network_links.csv, zone_connectors.csv, skims_summary.csv, population_fit.csv, park_and_ride_lots.csv, configs_override/",
            "results": "results/: households.csv, persons.csv, tours.csv, trips.csv, joint_tour_participants.csv, link_volumes.csv, link_volumes.geojson, zone_summary.csv",
            "notices": "notices.json: every default, estimate, and data gap, by stage, with counts",
            "timings": "timings.json (varies between runs)",
        },
    });
    if st.external.is_some() {
        let listed = summary["files"]["results"].as_str().unwrap_or_default();
        summary["files"]["results"] = serde_json::json!(format!(
            "{listed}, external_trips.csv, truck_trips.csv, external_stations.csv, station_crossings.csv, freeway_ramps.csv"
        ));
    }
    if let Some(legs) = last.external.as_ref().and_then(|e| e.park_ride.as_ref()) {
        summary["park_ride"] = serde_json::json!({
            "method": crate::drive_access::METHOD,
            "last_iteration": legs,
            "assigned_miles_inside_region": figs.vmt_inside_park_ride,
            "file": crate::drive_access::FILE,
        });
        let listed = summary["files"]["results"].as_str().unwrap_or_default();
        summary["files"]["results"] =
            serde_json::json!(format!("{listed}, {}", crate::drive_access::FILE));
    }
    if let Some(t) = &transit {
        let listed = summary["files"]["results"].as_str().unwrap_or_default();
        summary["files"]["results"] = serde_json::json!(format!("{listed}, {}", t.files));
    }
    // Only a run that adjusted its constants has this section, so every
    // other run's summary is what it was before the option existed.
    if let Some(a) = &fb.adjustment {
        summary["constant_adjustment"] = crate::adjust::summary_json(a);
    }
    // Likewise the options of crate::options.
    if let Some(o) = crate::options::record_json(ctx.opts) {
        summary[crate::options::RECORD_KEY] = o;
    }
    if let Some(v) = &stats.vehicles {
        let regional = crate::vehicles::regional_constants(pop.persons, pop.acs_year);
        summary[crate::vehicles::KEY] =
            crate::vehicles::summary_json(v, stats.households, &regional);
        summary["files"]["results"] = serde_json::Value::String(format!(
            "{}, vehicles.csv",
            summary["files"]["results"].as_str().unwrap_or_default()
        ));
    }
    if let Some(stats) = &stats.school_escorting {
        summary[crate::school_escorting::KEY] = serde_json::json!({
            "what_it_means": crate::school_escorting::TEXT,
            "correction": crate::school_escorting::CORRECTION,
            "counts": stats,
            "measure": "One group is one adult accompanying one or more children in one direction. A group may visit several schools. Student totals count each child once for the day. Drop-offs and pickups count groups, not vehicles at a school entrance.",
        });
        summary["files"]["results"] = serde_json::Value::String(format!(
            "{}, escort_bundles.csv",
            summary["files"]["results"].as_str().unwrap_or_default()
        ));
    }
    if !stats.workers_by_telecommute.is_empty() {
        summary[crate::options::TELECOMMUTE_KEY] = crate::options::summary_json(
            &stats.workers_by_telecommute,
            &stats.work_tours_by_telecommute,
        );
    }
    // The summary as the results hash covers it, then the reality check
    // digest put in as text, so the hashed part is the same bytes whatever
    // the observed data said (see crate::check::summary_with_digest).
    let summary_file = ctx.paths.root.join("summary.json");
    let mut core =
        serde_json::to_string_pretty(&summary).map_err(|e| RunError::io(&summary_file, e))?;
    core.push('\n');
    write_file(
        &summary_file,
        crate::check::summary_with_digest(&core, &check)?,
    )?;
    write_json(
        &ctx.paths.root.join("notices.json"),
        &notices_json(&unique, &ctx.model_status),
    )?;
    write_json(
        &ctx.paths.root.join("provenance.json"),
        &provenance_json(&ctx.ledger, &ctx.model_status),
    )?;
    write_file(
        &ctx.paths.root.join("README.txt"),
        readme(st, &ctx.model_status),
    )?;
    Ok(())
}

/// The `transit` section of `summary.json`: the assignment's totals and
/// busiest routes, and the zone pairs with a drive access path in the AM
/// period. Null when the region has no transit feed.
fn transit_summary(
    t: Option<&crate::transit::TransitSummary>,
    st: &RegionState,
) -> serde_json::Value {
    let Some(t) = t else {
        return serde_json::Value::Null;
    };
    let mut v = serde_json::to_value(t).expect("the transit summary serializes");
    let pairs: Vec<serde_json::Value> = st
        .skims
        .as_ref()
        .map(|s| {
            s.drive_pairs
                .iter()
                .filter(|d| d.period == "AM")
                .map(|d| serde_json::json!({"path": d.path, "zone_pairs_with_path": d.pairs_with_path}))
                .collect()
        })
        .unwrap_or_default();
    v["drive_access_zone_pairs_am"] = serde_json::Value::Array(pairs);
    v["limits"] = serde_json::json!(crate::transit::LIMITS);
    v
}

/// The `work_from_home` section of `summary.json`: the ACS target, what
/// the step reached in the reported iteration, and its limits.
fn work_from_home_summary(
    fb: &crate::feedback::FeedbackResult,
    last: &crate::feedback::IterationRecord,
) -> serde_json::Value {
    let target = fb.work_from_home_acs.as_ref().map(|a| {
        let (share, moe) = a.work_from_home_share();
        serde_json::json!({
            "share": share,
            "margin_of_error_90": moe,
            "workers": a.workers,
            "workers_at_home": a.at_home,
            "table": crate::work_from_home::TABLE,
            "source": a.source(),
            "years": format!("{}-{}", a.first_year, a.last_year),
            "vintage_note": a.vintage_note,
        })
    });
    serde_json::json!({
        "about": "Workers who work from home on the model day: the pack's work_from_home option with the target share from ACS B08301 (workers who worked from home over all workers, the region's counties summed, the population's ACS release; margin of error by the Census formula for a proportion).",
        "target": target,
        "model": last.work_from_home.as_ref().map(|w| serde_json::json!({
            "workers": w.workers,
            "workers_at_home": w.working_from_home,
            "share": w.share(),
            "target_reached": w.reached,
            "passes": w.passes.len(),
            "max_passes": w.max_passes,
            "tolerance": w.tolerance,
            "by_pass": w.passes,
        })),
        "limits": crate::work_from_home::LIMITS,
    })
}

/// The outside-work share uses observed OD weights, including explicitly
/// dated substitutes. The residence check has a different denominator.
pub(crate) fn commute_summary(e: &crate::external::ExternalSetup) -> serde_json::Value {
    let (Some(lodes), Some(f)) = (&e.lodes, &e.factors) else {
        return serde_json::Value::Null;
    };
    let unrouted = e.commute.unrouted_residents + e.commute.unrouted_inbound;
    serde_json::json!({
        "basis": lodes.basis,
        "method": "Each home zone uses the share of observed resident job flows that go outside. Earlier out-of-state files supplement those flows but stay outside same-year residence comparisons.",
        "resident_jobs_inside": lodes.live_and_work_inside.iter().sum::<f64>(),
        "resident_jobs_outside": lodes.total_out(),
        "jobs_held_by_nonresidents": lodes.total_in(),
        "outside_counties": e.outside_counties,
        "jobs_without_zone": lodes.unzoned,
        "estimated_residents_working_outside": e.out_share.iter().zip(&e.workers).map(|(a, w)| a * w).sum::<f64>(),
        "unrouted_residents": e.commute.unrouted_residents,
        "unrouted_nonresidents": e.commute.unrouted_inbound,
        "unrouted_vehicle_trips": unrouted * f.vehicle_trips_per_worker(),
        "vehicle_trips_per_worker": f.vehicle_trips_per_worker(),
        "factors": f,
    })
}

/// The `external_and_trucks` section of `summary.json`: stations, daily
/// vehicle trips by component and class in the reported iteration, and what
/// was left out. Null when the run set up no external travel.
fn external_summary(
    st: &RegionState,
    last: &crate::feedback::IterationRecord,
) -> serde_json::Value {
    let (Some(e), Some(r)) = (st.external.as_ref(), last.external.as_ref()) else {
        return serde_json::Value::Null;
    };
    let get = |name: &str| {
        r.components
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| *v)
            .sum::<f64>()
    };
    let sum_of = |prefix: &str| {
        r.components
            .iter()
            .filter(|(n, _)| n.starts_with(prefix))
            .map(|(_, v)| *v)
            .sum::<f64>()
    };
    let counted = e.stations.iter().filter(|s| s.count.is_some()).count();
    serde_json::json!({
        "about": "Daily vehicle trips in the last iteration. The model uses LODES to place commuters and HPMS counts or estimates to size through, non-work and truck trips at the boundary. Trucks inside the region use 1996 QRFM rates. See notices.json for sources and assumptions. These results are uncalibrated.",
        "stations": e.stations.len(),
        "stations_with_hpms_count": counted,
        "corridor_method": crate::external::corridor::METHOD,
        "freeway_corridors": e.corridors,
        "corridors_skipped": e.corridor_skips,
        "station_daily_volume": e.stations.iter().map(|s| s.aadt).sum::<f64>(),
        "commuting": commute_summary(e),
        "commute_vehicle_trips": {
            "residents_working_outside": get("commute_residents_to_work") + get("commute_residents_from_work"),
            "nonresidents_working_inside": get("commute_nonresidents_to_work") + get("commute_nonresidents_from_work"),
        },
        "resident_vehicle_trips_removed_from_work_tours": r.resident_vehicle_trips_removed,
        "resident_vehicle_trips_removed_from_nonwork_tours": {
            "about": "The residents' share of non-work trips across the edge, taken out of the resident model's non-work tours when they load the roads (the resident model makes those trips inside the region). Asked for: that share of nonwork_crossing_vehicle_trips; removed: what each zone's own non-work trips could give.",
            "residents_share": crate::external::factors::NONWORK_RESIDENT_SHARE,
            "asked": r.resident_nonwork_removal.asked,
            "removed": r.resident_nonwork_removal.removed,
        },
        "nonwork_crossing_vehicle_trips": sum_of("nonwork_crossing_"),
        "nonwork_crossing_residents": get("nonwork_crossing_residents"),
        "through_over_count": e.split.iter().map(|s| s.through_over_count).sum::<f64>(),
        "commute_over_count": e.split.iter().map(|s| s.commute_over_count).sum::<f64>(),
        "through_vehicle_trips": sum_of("through_"),
        "truck_trips_crossing_edge": get("external_single_unit") + get("external_combination"),
        "commercial_trips_inside": {
            "light": get("internal_light"),
            "single_unit": get("internal_single_unit"),
            "combination": get("internal_combination"),
        },
        "by_component": r.components.iter().map(|(n, v)| serde_json::json!({"component": n, "daily_vehicle_trips": v})).collect::<Vec<_>>(),
        "by_class": r.vehicle_trips_by_class.iter().map(|(n, v)| serde_json::json!({"class": n, "daily_vehicle_trips": v})).collect::<Vec<_>>(),
        "unplaced": r.unplaced,
        "not_modeled": e.not_modeled,
        "files": "results/external_trips.csv, results/truck_trips.csv, results/external_stations.csv, results/station_crossings.csv, results/freeway_ramps.csv",
    })
}

/// Notices with the same topic and text raised by more than one stage (a
/// dataset read again by a later builder) appear once, under the first stage.
fn unique_notices(items: &[crate::RunNotice]) -> Vec<crate::RunNotice> {
    let mut seen = std::collections::BTreeSet::new();
    items
        .iter()
        .filter(|n| seen.insert((n.topic.clone(), n.message.clone())))
        .cloned()
        .collect()
}

fn facts_hs(lu: &tm_zones::LandUseTable) -> f64 {
    lu.rows.iter().map(|r| r.HSENROLL).sum()
}

fn readme(st: &RegionState, status: &str) -> String {
    format!(
        "Travel model run for {}\n\
         \n\
         Status: {}\n\
         \n\
         summary.json      totals, mode shares, vehicle miles, convergence, fit of workers to jobs, what is not modeled\n\
         reality_check.json  the model beside public observed data (ACS, LODES, HPMS counts, NTD boardings); not a judgment of the model\n\
         notices.json      every default, estimate, and data gap, by stage\n\
         provenance.json   every public dataset read, with source, year, license, attribution, and when it was downloaded\n\
         run.json          region, seed, settings, model pack, the build, and the OpenStreetMap extract read\n\
         timings.json      time by stage and model step (varies between runs)\n\
         manifest.json     SHA-256 of every file, and one for the results as a whole\n\
         inputs/           the model inputs built for the region\n\
         results/          households, persons, tours, trips, link volumes, zone summary, external trips, transit loads\n\
         work/             what resume needs; not a result\n\
         \n\
         Road data: (c) OpenStreetMap contributors, under the Open Database License. A road network\n\
         derived from it and shared stays under that license.\n",
        st.region().name,
        status
    )
}

/// Writes `timings.json` and `manifest.json`. Returns the results hash.
pub fn write_manifest(ctx: &RunContext<'_>) -> Result<String> {
    write_json(
        &ctx.paths.root.join("timings.json"),
        &serde_json::json!({
            "varies_between_runs": true,
            "finished_utc": tm_data::utc::now_rfc3339(),
            "threads": ctx.opts.threads,
            "timings": ctx.timings,
        }),
    )?;
    write_manifest_for(&ctx.paths.root)
}

/// Writes `manifest.json` for a run folder from the files in it, and
/// returns the results hash. Only the model run creates this record.
/// Later comparisons must never replace it.
pub fn write_manifest_for(root: &std::path::Path) -> Result<String> {
    let status = run_status(root);
    let (entries, results) = manifest_values(root, false)?;
    publish_manifest(root, &status, &entries, &results)?;
    Ok(results)
}

fn manifest_values(
    root: &std::path::Path,
    count_build: bool,
) -> Result<(Vec<serde_json::Value>, String)> {
    let mut entries = Vec::new();
    let mut h = tm_data::sha256::Sha256::new();
    for rel in manifest_paths(root)? {
        let p = root.join(&rel);
        let (sha, size) = tm_data::sha256::sha256_file(&p).map_err(|e| RunError::io(&p, e))?;
        let repeats = in_results_hash(&rel);
        let mut entry =
            serde_json::json!({"path": rel, "sha256": sha, "bytes": size, "repeats": repeats});
        if repeats {
            let hashed = if count_build && rel == "run.json" {
                None
            } else {
                hashed_sha256(&rel, &p, &sha)?
            };
            h.update(rel.as_bytes());
            h.update(b"\0");
            h.update(hashed.as_ref().map_or(sha.as_str(), |(_, s)| s).as_bytes());
            h.update(b"\n");
            if let Some((field, hashed)) = hashed {
                // What repeats, and what results_sha256 counts, is the file
                // without its reality check digest or build identity.
                entry[field] = serde_json::json!(hashed);
            }
        }
        entries.push(entry);
    }
    Ok((entries, h.finalize_hex()))
}

fn publish_manifest(
    root: &std::path::Path,
    status: &str,
    entries: &[serde_json::Value],
    results: &str,
) -> Result<()> {
    write_json(
        &root.join("manifest.json"),
        &serde_json::json!({
            "model_status": status,
            "results_sha256": results,
            "observation_inputs": crate::check::observation_inputs(root)?,
            "about": "results_sha256 covers every file marked repeats: what the model was given and what it produced (inputs/, results/, run.json, summary.json, README.txt). Those files must be identical for the same data and seed at any thread count. summary.json is counted without its reality_check entry (its checksum in that form is listed as sha256_without_reality_check), because that entry sets the model beside observed data. run.json is counted without its build and run_key values (its checksum in that form is listed as sha256_without_build): the build identity changes with any edit to the program's source, so leaving it out lets the hash show whether a change to the program changed the results. The build identity stays in run.json and in the run key, so a resumed run cannot mix versions of the program. Left out, with their own checksums listed: timings.json (the clock and the machine), provenance.json (when and how each dataset was downloaded), notices.json (some notices state the date a file was checked or what the cache held), and reality_check.json (observed data, which its publisher can revise, and which `travel-model check` can compute again for a finished run). The observation_inputs section checks the working files needed to repeat a comparison. It is separate from the results signature. Removing the work folder still allows verification of the model outputs. Later comparisons and personal files in exports/ are separate.",
            "files": entries,
        }),
    )
}

/// A read-only comparison with the recorded manifest. This checks for
/// damage and file mix-ups, not the identity of the person who made it.
#[derive(Debug, Serialize)]
pub struct VerifiedRun {
    pub files: usize,
    pub results_sha256: String,
}

/// Recompute file checksums and the projected model signature, including
/// the checksums of varying files omitted from the repeatable signature.
/// File names in the stored manifest are never used to select files to open.
pub fn verify_saved_run(root: &std::path::Path) -> Result<VerifiedRun> {
    verify_manifest(root, false).map(|(run, _, _)| run)
}

/// Refreshing an earlier run may explicitly allow the original rule that
/// hashed all of run.json. Still recompute *every* entry and the signature.
/// Return the exact manifest read so a caller can detect a concurrent change.
pub(crate) fn verify_manifest(
    root: &std::path::Path,
    allow_old_rule: bool,
) -> Result<(VerifiedRun, serde_json::Value, String)> {
    let path = root.join("manifest.json");
    let meta = std::fs::symlink_metadata(&path).map_err(|e| RunError::io(&path, e))?;
    crate::context::check_member(root, &path, &meta)?;
    let bytes = crate::context::read_file(&path)?;
    let manifest: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| RunError::io(&path, e))?;
    let saved = manifest["files"]
        .as_array()
        .filter(|files| !files.is_empty())
        .ok_or_else(|| RunError::Usage("The run has no list of file checksums.".into()))?;
    let old_rule = allow_old_rule
        && manifest.get("observation_inputs").is_none()
        && saved.iter().any(|entry| {
            entry["path"] == "run.json" && entry.get("sha256_without_build").is_none()
        });
    let (actual, signature) = manifest_values(root, old_rule)?;
    let mut by_path = BTreeMap::new();
    for f in saved {
        let name = f["path"]
            .as_str()
            .ok_or_else(|| RunError::Usage("A saved checksum has no file name.".into()))?;
        if by_path.insert(name, f).is_some() {
            return Err(RunError::Usage(format!("The run lists {name} twice.")));
        }
    }
    for name in [
        "run.json",
        "summary.json",
        "timings.json",
        "notices.json",
        "provenance.json",
        "README.txt",
        "inputs/zones.geojson",
        "results/link_volumes.csv",
        "results/link_volumes.geojson",
        "results/zone_summary.csv",
        "results/trips.csv",
    ] {
        if !by_path.contains_key(name) {
            return Err(RunError::Usage(format!(
                "The run has no checksum for {name}."
            )));
        }
    }
    for f in &actual {
        let name = f["path"].as_str().expect("generated file name");
        match by_path.remove(name) {
            Some(old) if old == f => (),
            Some(_) => {
                return Err(RunError::Usage(format!(
                    "{name} differs from its saved record."
                )));
            }
            None => {
                return Err(RunError::Usage(format!(
                    "The run has an unlisted file at {name}."
                )));
            }
        }
    }
    if let Some((name, _)) = by_path.first_key_value() {
        return Err(RunError::Usage(format!("The run is missing {name}.")));
    }
    if saved != &actual || manifest["results_sha256"].as_str() != Some(&signature) {
        return Err(RunError::Usage(
            "The order of the files or the results signature differs from the saved record.".into(),
        ));
    }
    let run: serde_json::Value = crate::context::read_json(&root.join("run.json"))?;
    let summary: serde_json::Value = crate::context::read_json(&root.join("summary.json"))?;
    if run["program"] != "travel-model"
        || !run["model_status"]
            .as_str()
            .is_some_and(|label| label.split_whitespace().next() == Some("uncalibrated"))
        || run["model_status"] != summary["model_status"]
        || run["model_status"] != manifest["model_status"]
    {
        return Err(RunError::Usage(
            "The saved files do not agree on the model and its uncalibrated status.".into(),
        ));
    }
    Ok((
        VerifiedRun {
            files: actual.len(),
            results_sha256: signature,
        },
        manifest,
        tm_data::sha256::sha256_hex(&bytes),
    ))
}

/// The label a run folder's `run.json` holds, or [`MODEL_STATUS`] when it
/// holds none.
pub fn run_status(root: &std::path::Path) -> String {
    crate::context::read_json::<serde_json::Value>(&root.join("run.json"))
        .ok()
        .and_then(|v| v.get("model_status")?.as_str().map(str::to_string))
        .unwrap_or_else(|| MODEL_STATUS.to_string())
}

/// Adds the status to a GeoJSON text (re-exported for other stages).
pub fn geojson_status(text: &str) -> String {
    add_geojson_status(text)
}

#[cfg(test)]
mod tests {
    #[test]
    fn resident_miles_count_internal_and_crossing_residents_only() {
        // drive alone, shared ride 2, shared ride 3+, then external auto,
        // light commercial, single-unit and combination trucks.
        assert_eq!(
            crate::assign::all_class_names()[..3],
            crate::assign::CLASSES.map(|c| c.0)
        );
        let v = [1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0];
        assert_eq!(
            crate::assign::all_class_names()[7],
            "resident_external_auto"
        );
        assert_eq!(super::resident_vehicles(&v), 135.0);
        assert_eq!(
            super::resident_vehicles(&[1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0]),
            391.0
        );
        assert_eq!(super::resident_vehicles(&v[..7]), 7.0);
        assert_eq!(super::resident_vehicles(&v[..3]), 7.0);
    }

    use super::*;

    #[test]
    fn model_limits_follow_run_options() {
        for hybrid in [true, false] {
            for adjusted in [true, false] {
                let text = model_limits(hybrid, adjusted).join(" ");
                assert!(text.contains("uncalibrated"));
                assert_eq!(text.contains("frequency is off"), !hybrid);
                assert_eq!(text.contains("adjusted against local targets"), adjusted);
            }
        }
    }

    #[test]
    fn the_results_hash_leaves_out_how_and_when_data_was_downloaded() {
        for rel in [
            "results/trips.csv",
            "results/link_volumes.csv",
            "inputs/land_use.csv",
            "inputs/configs_override/settings.yaml",
            "run.json",
            "summary.json",
            "README.txt",
        ] {
            assert!(in_results_hash(rel), "{rel} is a result");
        }
        for rel in [
            "provenance.json",
            "notices.json",
            "timings.json",
            "manifest.json",
            "work/state/zones.json",
            "exports/map.png",
            "notes.txt",
            // Observed data, which its publisher can revise.
            "reality_check.json",
        ] {
            assert!(!in_results_hash(rel), "{rel} is not a result");
        }
    }

    #[test]
    fn saved_files_check_detects_damage_without_rewriting_the_run() {
        use crate::context::{read_file, read_json, write_file};
        let dir = std::env::temp_dir().join(format!("tm-verified-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let label = MODEL_STATUS;
        write_json(&dir.join("run.json"),&serde_json::json!({"program":"travel-model","model_status":label,"build":"v","run_key":"key"})).unwrap();
        write_json(
            &dir.join("summary.json"),
            &serde_json::json!({"model_status":label,"reality_check":{"observed":54}}),
        )
        .unwrap();
        for name in [
            "timings.json",
            "notices.json",
            "provenance.json",
            "reality_check.json",
            "README.txt",
            "inputs/zones.geojson",
            "results/link_volumes.csv",
            "results/link_volumes.geojson",
            "results/zone_summary.csv",
            "results/trips.csv",
        ] {
            write_file(&dir.join(name), b"same").unwrap();
        }
        let digest = write_manifest_for(&dir).unwrap();
        let manifest = dir.join("manifest.json");
        let original = read_file(&manifest).unwrap();
        let record: serde_json::Value = read_json(&manifest).unwrap();
        let verified = verify_saved_run(&dir).unwrap();
        assert_eq!(verified.results_sha256, digest);
        assert_eq!(verified.files, 12);
        for name in [
            "exports/map.png",
            "work/feedback/state.json",
            "notes.txt",
            "results/trips.csv.partial",
        ] {
            write_file(&dir.join(name), b"unrelated").unwrap();
        }
        assert_eq!(verify_saved_run(&dir).unwrap().results_sha256, digest);
        assert!(
            crate::check::hashed_files_changed(&dir)
                .unwrap()
                .unwrap()
                .is_empty()
        );
        for name in [
            "results/trips.csv",
            "timings.json",
            "reality_check.json",
            "run.json",
            "summary.json",
        ] {
            let path = dir.join(name);
            let old = read_file(&path).unwrap();
            write_file(&path, b"edit").unwrap();
            let err = verify_saved_run(&dir).unwrap_err().to_string();
            assert!(err.contains(name), "{err}");
            write_file(&path, old).unwrap();
        }
        std::fs::remove_file(dir.join("inputs/zones.geojson")).unwrap();
        assert!(
            verify_saved_run(&dir)
                .unwrap_err()
                .to_string()
                .contains("missing inputs/zones.geojson")
        );
        write_file(&dir.join("inputs/zones.geojson"), b"same").unwrap();
        write_file(&dir.join("inputs/another.csv"), b"extra").unwrap();
        assert!(
            verify_saved_run(&dir)
                .unwrap_err()
                .to_string()
                .contains("unlisted file")
        );
        std::fs::remove_file(dir.join("inputs/another.csv")).unwrap();
        assert_eq!(read_file(&manifest).unwrap(), original);
        let mut damaged = record.clone();
        damaged["results_sha256"] = serde_json::json!("0".repeat(64));
        write_json(&manifest, &damaged).unwrap();
        assert!(
            verify_saved_run(&dir)
                .unwrap_err()
                .to_string()
                .contains("results signature")
        );
        let mut duplicate = record.clone();
        duplicate["files"][1] = record["files"][0].clone();
        write_json(&manifest, &duplicate).unwrap();
        assert!(
            verify_saved_run(&dir)
                .unwrap_err()
                .to_string()
                .contains("twice")
        );
        let mut reordered = record.clone();
        reordered["files"].as_array_mut().unwrap().swap(0, 1);
        write_json(&manifest, &reordered).unwrap();
        assert!(verify_saved_run(&dir).is_err());
        for (i, field) in [(0, "repeats"), (0, "bytes"), (0, "sha256")] {
            let mut changed = record.clone();
            changed["files"][i][field] = serde_json::Value::Null;
            write_json(&manifest, &changed).unwrap();
            assert!(verify_saved_run(&dir).is_err(), "{field}");
        }
        let mut bad_label = record.clone();
        bad_label["model_status"] = serde_json::json!("calibrated");
        write_json(&manifest, &bad_label).unwrap();
        assert!(
            verify_saved_run(&dir)
                .unwrap_err()
                .to_string()
                .contains("uncalibrated status")
        );
        write_file(&manifest, original).unwrap();
        assert_eq!(verify_saved_run(&dir).unwrap().results_sha256, digest);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The hash counts summary.json without its reality check digest, so
    /// observed data cannot move it, and a manifest written again after the
    /// check is recomputed gives the same hash.
    #[test]
    fn the_results_hash_does_not_move_with_the_reality_check() {
        let dir = std::env::temp_dir().join(format!("tm-run-manifest-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(dir.join("results")).unwrap();
        let core = serde_json::json!({
            "model_status": MODEL_STATUS,
            "totals": {"person_trips": 0.1 + 0.2},
            "seed": 1,
        });
        let mut text = serde_json::to_string_pretty(&core).unwrap();
        text.push('\n');
        write_file(&dir.join("summary.json"), &text).unwrap();
        write_file(&dir.join("results").join("trips.csv"), "trip_id\n1\n").unwrap();
        let before = write_manifest_for(&dir).unwrap();

        // A check with one comparison, then another check with none.
        let digest = |n: usize| crate::check::Digest {
            about: "a".into(),
            file: crate::check::CHECK_FILE.into(),
            model_label: "uncalibrated".into(),
            comparisons: Vec::new(),
            not_run: (0..n)
                .map(|k| tm_check::check::NotRun {
                    key: format!("k{k}"),
                    title: "t".into(),
                    reason: "r".into(),
                })
                .collect(),
        };
        for n in [1, 0, 3] {
            let with = crate::check::summary_with_digest(&text, &digest(n)).unwrap();
            assert_ne!(with, text);
            write_file(&dir.join("summary.json"), &with).unwrap();
            write_file(
                &dir.join(crate::check::CHECK_FILE),
                format!("{{\"n\": {n}}}\n"),
            )
            .unwrap();
            assert_eq!(
                write_manifest_for(&dir).unwrap(),
                before,
                "the check moved the results hash"
            );
        }
        let m: serde_json::Value = crate::context::read_json(&dir.join("manifest.json")).unwrap();
        let entry = |path: &str| {
            m["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|f| f["path"] == path)
                .unwrap_or_else(|| panic!("{path} is not listed"))
                .clone()
        };
        assert_eq!(entry("reality_check.json")["repeats"], false);
        let s = entry("summary.json");
        assert_eq!(s["repeats"], true);
        assert_eq!(
            s["sha256_without_reality_check"],
            tm_data::sha256::sha256_hex(text.as_bytes()),
            "the summary is counted as it was before the digest went in"
        );
        // A change to a model result still moves it.
        write_file(&dir.join("results").join("trips.csv"), "trip_id\n2\n").unwrap();
        assert_ne!(write_manifest_for(&dir).unwrap(), before);
        // So does a change to the summary outside the digest.
        write_file(&dir.join("results").join("trips.csv"), "trip_id\n1\n").unwrap();
        assert_eq!(write_manifest_for(&dir).unwrap(), before);
        let with = crate::check::summary_with_digest(&text, &digest(1)).unwrap();
        write_file(
            &dir.join("summary.json"),
            with.replace("\"seed\": 1", "\"seed\": 2"),
        )
        .unwrap();
        assert_ne!(write_manifest_for(&dir).unwrap(), before);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_changes_list_names_a_recode_only_when_one_was_made() {
        let none = donor_changes(2024, &[], &["a setting".to_string()], &[]);
        assert!(
            none.iter().any(|c| c.contains("no model was skipped")),
            "{none:?}"
        );
        let skipped = donor_changes(2024, &[], &[], &[("joint_tour_frequency".to_string(), 2)]);
        assert!(
            skipped
                .iter()
                .any(|c| c.contains("joint_tour_frequency was skipped in 2 batch(es)")),
            "{skipped:?}"
        );
        assert!(
            !none.iter().any(|c| c.contains("tudents")),
            "no change about students when none was recoded: {none:?}"
        );
        assert_eq!(none.last().unwrap(), "a setting");
        let some = donor_changes(2024, &[("university".to_string(), 2071)], &[], &[]);
        let line = some
            .iter()
            .find(|c| c.contains("2071 persons"))
            .expect("the recode is listed");
        assert!(line.contains("modeled as non-students"), "{line}");
        assert!(line.contains("university"), "{line}");
        assert!(
            !some.iter().any(|c| c.contains("no usual school location")),
            "the engine option the run no longer relies on is not listed"
        );
    }
}

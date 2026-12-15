//! Stage 1, fetching public data, and the two lookups the command line
//! offers before a run: what a region's data would download, and county
//! search by name.
//!
//! The stage runs `tm_data::gather::model_input_steps`, the same steps the
//! app's data review screen runs, so a dataset added there is fetched here
//! with no change to this crate. Online, missing files are downloaded;
//! offline, the stage plans instead and stops with the list of files the
//! cache lacks.

use serde::{Deserialize, Serialize};
use tm_data::gather::{self, GatherReport, StepState};
use tm_data::region::CountyList;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};

use crate::context::{RunContext, read_json, write_json};
use crate::regionbuild::RegionState;
use crate::{Result, RunError};

/// Keep the run key, summary, and default name consistent with the set
/// of counties the model actually uses, including on resume.
pub(crate) fn county_codes(counties: &[String]) -> Vec<&str> {
    let mut codes: Vec<_> = counties.iter().map(String::as_str).collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

/// The region for a list of five-digit county FIPS codes. `name` falls back
/// to the codes themselves.
pub fn region_of(counties: &[String], name: Option<&str>) -> Result<Region> {
    let fips: Vec<CountyFips> = counties
        .iter()
        .map(|c| {
            CountyFips::from_geoid(c)
                .map_err(|e| RunError::Usage(format!("{c} is not a county FIPS code: {e}")))
        })
        .collect::<Result<_>>()?;
    let name = name
        .map(str::to_string)
        .unwrap_or_else(|| format!("Counties {}", county_codes(counties).join(", ")));
    Region::new(name, fips).map_err(|e| RunError::Usage(e.to_string()))
}

/// Maximum length of the study name in the desktop app.
pub const MAX_REGION_NAME: usize = 120;

/// Both entry points use the Gazetteer's postal abbreviations and FIPS
/// order. The study name is part of the saved summary and results signature.
pub fn default_region_name(list: &CountyList, counties: &[String]) -> Option<String> {
    let codes = county_codes(counties);
    let names: Vec<_> = codes
        .iter()
        .map(|g| list.find(g).map(|c| format!("{}, {}", c.name, c.usps)))
        .collect::<Option<_>>()?;
    let first = names.first()?;
    let label = if names.len() <= 2 {
        names.join(" and ")
    } else {
        format!("{first} and {} other counties", names.len() - 1)
    };
    if label.chars().count() <= MAX_REGION_NAME {
        Some(label)
    } else {
        Some(match codes.as_slice() {
            [a] => format!("County {a}"),
            [a, b] => format!("Counties {a} and {b}"),
            _ => format!("County {} and {} other counties", codes[0], codes.len() - 1),
        })
    }
}

fn region_name(s: &mut DataSession, counties: &[String]) -> Option<String> {
    let list = s.county_list(YearChoice::Latest).ok()?;
    default_region_name(&list, counties)
}

/// The files a fetch stage saved for resume.
#[derive(Serialize, Deserialize)]
struct FetchState {
    region_name: String,
}

/// The region a finished fetch stage saved for a run folder: its counties
/// with the name the run gave it (`work/state/fetch.json`).
pub fn read_saved_region(state_file: &std::path::Path, counties: &[String]) -> Result<Region> {
    let f: FetchState = read_json(state_file)?;
    region_of(counties, Some(&f.region_name))
}

/// A missing observation may affect the model even if its builders have
/// a fallback. Only NTD can be refreshed without changing a model input.
pub fn is_check_step(id: &str) -> bool {
    id == "ntd"
}

fn optional_input_impact(id: &str) -> Option<&'static str> {
    match id {
        "hpms" => Some(
            "Without HPMS counts, boundary traffic includes commuters only. The model omits through trips and other vehicle trips across the boundary.",
        ),
        "lodes-outbound" => Some(
            "Missing outbound LODES files exclude residents who work in other states from the boundary commute estimate.",
        ),
        "acs-tracts-check" => Some(
            "Missing ACS tables can change the work-from-home target, commuting assumptions and any adjustment of borrowed constants.",
        ),
        _ => None,
    }
}

fn optional_step(id: &str) -> bool {
    is_check_step(id) || optional_input_impact(id).is_some()
}

/// Optional observation steps that did not finish, by title and reason in
/// step order. A step that failed gives its error; a step with files still
/// to download (an offline run on a cache that lacks them) gives the count.
pub fn check_data_gaps(report: &GatherReport) -> Vec<(String, String)> {
    report
        .steps
        .iter()
        .filter(|r| optional_step(&r.id))
        .filter_map(|r| {
            let why = match r.state {
                StepState::Ready => return None,
                StepState::Failed => r
                    .error
                    .clone()
                    .unwrap_or_else(|| "the step did not finish".into()),
                StepState::ToDownload => format!(
                    "{} file(s) it needs are not in the data cache{}",
                    r.missing.len(),
                    if report.offline {
                        ", and this run is offline"
                    } else {
                        " and could not be downloaded"
                    }
                ),
                StepState::Cancelled | StepState::NotRun => "the step did not run".into(),
            };
            Some((r.title.clone(), why))
        })
        .collect()
}

/// What the model's builders still lack after a plan or fetch: files not in
/// the cache, each once, and steps that failed. Optional observations
/// have explicit fallback warnings and are left out of both.
pub fn model_data_gaps(report: &GatherReport) -> (Vec<String>, Vec<String>) {
    let mut seen = std::collections::BTreeSet::new();
    let missing = report
        .steps
        .iter()
        .filter(|r| !optional_step(&r.id))
        .flat_map(|r| r.missing.iter())
        .filter(|f| (!f.is_listing || report.offline) && seen.insert(f.url.clone()))
        .map(|f| format!("{} ({})", f.what, f.url))
        .collect();
    let failed = report
        .steps
        .iter()
        .filter(|r| r.state == StepState::Failed && !optional_step(&r.id))
        .map(|r| format!("{}: {}", r.title, r.error.clone().unwrap_or_default()))
        .collect();
    (missing, failed)
}

pub fn fetch_stage(ctx: &mut RunContext<'_>, st: &mut RegionState, resumed: bool) -> Result<()> {
    let state_file = ctx.state_path("fetch.json");
    if resumed {
        let f: FetchState = read_json(&state_file)?;
        st.region = Some(region_of(&ctx.opts.counties, Some(&f.region_name))?);
        return Ok(());
    }
    let region = region_of(&ctx.opts.counties, ctx.opts.region_name.as_deref())?;
    let options = gather::GatherOptions {
        accept_nces_data_usage_agreement: ctx.opts.accept_nces_data_usage_agreement,
    };
    let steps = gather::model_input_steps_with(&options);
    let total = steps.len();
    let mut s = ctx.session(true)?;
    let report: GatherReport = if s.mode() == NetworkMode::Offline {
        let cancel = ctx.cancel.clone();
        gather::plan(&mut s, &steps, &region, &cancel, &mut |i, rep| {
            ctx.step(
                format!("Checked the cache for {}.", rep.title),
                i + 1,
                total,
            );
        })
    } else {
        let mut done = 0;
        gather::fetch_model(&mut s, &options, &region, &mut |_, rep| {
            if let Some(rep) = rep {
                done += 1;
                let label = match rep.state {
                    StepState::Ready => "Downloaded or verified",
                    StepState::Cancelled => "Stopped",
                    _ => "Could not complete",
                };
                ctx.step(format!("{label} {}.", rep.title), done, total);
            }
        })
    };
    ctx.check_cancel()?;
    let (missing, failed) = model_data_gaps(&report);
    for (title, why) in check_data_gaps(&report) {
        let impact = report
            .steps
            .iter()
            .find(|r| r.title == title)
            .and_then(|r| optional_input_impact(&r.id));
        if let Some(impact) = impact {
            ctx.warning(
                "model-input-gap",
                format!("{title} is unavailable ({why}). {impact} Rerun the model once the data are available. Updating the comparison alone leaves the modeled travel unchanged."),
            );
        } else {
            ctx.warning(
                "reality-check-data",
                format!("{title} is unavailable ({why}). The transit comparison needs these observations. Update the comparison after downloading them."),
            );
        }
    }
    // The fetch report records which files this run downloaded and when, so
    // it goes to the run log, not the hashed outputs. Its ledger stays out
    // of the run's provenance too: a fetch on an empty cache records the
    // large files it reads to build extracts (the national CCD file, for
    // one), while a fetch on a filled cache finds the extracts and records
    // nothing, so the provenance would depend on the cache's history. Each
    // builder stage reads its data again from the cache, records exactly
    // what it read (each extract names the file it came from), and raises
    // the notices that apply.
    write_json(&ctx.paths.work.join("fetch_report.json"), &report)?;
    if !failed.is_empty() {
        return Err(RunError::Data {
            message: format!(
                "{} of {} data steps failed; the cache keeps every file that finished, so rerun with --resume once the cause is fixed",
                failed.len(),
                total
            ),
            missing: failed,
        });
    }
    if !missing.is_empty() {
        return Err(RunError::Data {
            message: if report.offline {
                format!(
                    "offline mode, and the cache at {} lacks {} files this region needs; run once online, or copy a cache that has them",
                    ctx.opts.cache_dir.display(),
                    missing.len()
                )
            } else {
                format!("{} files could not be downloaded", missing.len())
            },
            missing,
        });
    }
    let mut off = ctx.session(false)?;
    let name = ctx
        .opts
        .region_name
        .clone()
        .or_else(|| region_name(&mut off, &ctx.opts.counties))
        .unwrap_or_else(|| region.name.clone());
    // The Gazetteer gives the region its name, so it belongs in provenance.
    ctx.take_ledger(&mut off);
    let stats = s.stats();
    ctx.timings.log.push(format!(
        "fetch: {} dataset files for {name}; {} requests, {} files downloaded ({:.1} MB), cache {}",
        report.ledger.records.len(),
        stats.requests,
        stats.files_downloaded,
        stats.bytes_received as f64 / 1e6,
        ctx.opts.cache_dir.display()
    ));
    write_json(
        &state_file,
        &FetchState {
            region_name: name.clone(),
        },
    )?;
    st.region = Some(region_of(&ctx.opts.counties, Some(&name))?);
    Ok(())
}

/// One dataset a region needs, for `travel-model plan`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DatasetPlan {
    pub step: String,
    pub title: String,
    /// `ready` (cached), `to_download`, `failed`.
    pub state: String,
    pub files: Vec<PlannedFileLine>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlannedFileLine {
    pub what: String,
    pub url: String,
    pub size_bytes: Option<u64>,
    pub note: Option<String>,
}

/// Lists every dataset a region needs and what a download would fetch,
/// without downloading any data file. Online, sizes are asked of each
/// server; offline, only the cache is read.
pub fn plan_datasets(
    counties: &[String],
    cache_dir: &std::path::Path,
    offline: bool,
) -> Result<(Vec<DatasetPlan>, GatherReport)> {
    let region = region_of(counties, None)?;
    let mut o = SessionOptions::new(cache_dir);
    o.mode = if offline {
        NetworkMode::Offline
    } else {
        NetworkMode::Online
    };
    let mut s = DataSession::new(o).map_err(|e| RunError::Data {
        message: format!(
            "the data cache at {} cannot be used: {e}",
            cache_dir.display()
        ),
        missing: Vec::new(),
    })?;
    let steps = gather::model_input_steps();
    let r = gather::plan(
        &mut s,
        &steps,
        &region,
        &tm_data::CancelFlag::new(),
        &mut |_, _| {},
    );
    let out = r
        .steps
        .iter()
        .map(|st| DatasetPlan {
            step: st.id.clone(),
            title: st.title.clone(),
            state: match st.state {
                StepState::Ready => "ready",
                StepState::ToDownload => "to_download",
                StepState::Failed => "failed",
                StepState::Cancelled => "cancelled",
                StepState::NotRun => "not_run",
            }
            .into(),
            files: st
                .missing
                .iter()
                .map(|f| PlannedFileLine {
                    what: f.what.clone(),
                    url: f.url.clone(),
                    size_bytes: f.size_bytes,
                    note: f.size_note.clone(),
                })
                .collect(),
            error: st.error.clone(),
        })
        .collect();
    Ok((out, r))
}

/// One county found by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountyHit {
    pub fips: String,
    pub name: String,
    pub state: String,
    pub land_square_miles: f64,
}

/// Counties whose "name, state" contains `text` (case ignored), from the
/// Census Gazetteer counties file (read from the cache, or downloaded once
/// when online).
pub fn county_search(
    text: &str,
    cache_dir: &std::path::Path,
    offline: bool,
) -> Result<Vec<CountyHit>> {
    let mut o = SessionOptions::new(cache_dir);
    o.mode = if offline {
        NetworkMode::Offline
    } else {
        NetworkMode::Online
    };
    let mut s = DataSession::new(o).map_err(|e| RunError::Data {
        message: format!(
            "the data cache at {} cannot be used: {e}",
            cache_dir.display()
        ),
        missing: Vec::new(),
    })?;
    let list = s
        .county_list(YearChoice::Latest)
        .map_err(|e| RunError::Data {
            message: format!("the Census Gazetteer county list is not available: {e}"),
            missing: Vec::new(),
        })?;
    Ok(list
        .search(text)
        .into_iter()
        .map(|c| CountyHit {
            fips: c.fips.geoid(),
            name: c.name.clone(),
            state: c.usps.clone(),
            land_square_miles: c.land_area_m2 as f64 / 2_589_988.110_336,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_data::gather::{PlannedFile, StepReport};

    #[test]
    fn region_suggestions_match_regardless_of_order_and_fit_the_study_name_field() {
        let gazetteer = "USPS|GEOID|NAME|ALAND|AWATER|INTPTLAT|INTPTLONG\n\
                         VT|50027|Windsor County|100|0|1|1\n\
                         NH|33019|Sullivan County|100|0|1|1\n";
        let mut list = CountyList {
            year: 2026,
            counties: tm_data::region::parse_gazetteer_counties(gazetteer).unwrap(),
        };
        let codes = ["50027".to_string(), "33019".into(), "50027".into()];
        assert_eq!(
            default_region_name(&list, &codes).as_deref(),
            Some("Sullivan County, NH and Windsor County, VT")
        );
        assert!(default_region_name(&list, &["06057".into()]).is_none());
        assert!(default_region_name(&list, &[]).is_none());
        list.counties[0].name = "á".repeat(MAX_REGION_NAME - 4);
        assert_eq!(
            default_region_name(&list, &codes[1..2])
                .unwrap()
                .chars()
                .count(),
            MAX_REGION_NAME
        );
        assert_eq!(
            default_region_name(&list, &codes).as_deref(),
            Some("Counties 33019 and 50027")
        );
        assert_eq!(
            region_of(&codes, Some("Upper Valley")).unwrap().name,
            "Upper Valley"
        );
    }

    fn step(id: &str, state: StepState, missing: &[&str], error: Option<&str>) -> StepReport {
        StepReport {
            id: id.into(),
            title: format!("{id} data"),
            state,
            missing: missing
                .iter()
                .map(|url| PlannedFile {
                    step_id: id.into(),
                    what: format!("file of {id}"),
                    url: (*url).into(),
                    cache_path: "x".into(),
                    reason: None,
                    size_bytes: None,
                    size_note: None,
                    is_listing: false,
                    range_read: false,
                })
                .collect(),
            error: error.map(str::to_string),
            note: None,
            not_sized: None,
        }
    }

    fn report(offline: bool, steps: Vec<StepReport>) -> GatherReport {
        GatherReport {
            region: region_of(&["50007".to_string()], None).unwrap(),
            kind: "fetch".into(),
            offline,
            created_utc: "2026-11-16T00:00:00Z".into(),
            to_download: steps.iter().flat_map(|s| s.missing.clone()).collect(),
            steps,
            ledger: Default::default(),
            known_bytes: 0,
            unknown_sizes: 0,
            range_read_files: 0,
            size_probe_failures: 0,
            size_probe_error: None,
        }
    }

    /// Observed data that cannot be had is a notice; a model input that
    /// cannot be had still stops the run.
    #[test]
    fn a_gap_in_the_reality_checks_data_does_not_stop_a_run() {
        use StepState::*;
        // Every step named here is a real gather step.
        let ids: Vec<String> = gather::model_input_steps()
            .iter()
            .map(|s| s.id.clone())
            .collect();
        for id in crate::check::CHECK_STEPS {
            assert!(ids.iter().any(|x| x == id), "{id} is not a gather step");
            assert!(optional_step(id));
            assert_eq!(is_check_step(id), id == "ntd");
            assert_eq!(optional_input_impact(id).is_some(), id != "ntd");
        }
        assert!(ids.iter().any(|x| x == "lodes") && !is_check_step("lodes"));

        // Online: the HPMS server is down and an NTD file will not download.
        let r = report(
            false,
            vec![
                step("lodes", Ready, &[], None),
                step("acs-tracts-check", Ready, &[], None),
                step("hpms", Failed, &[], Some("HTTP 503 from the server")),
                step("ntd", ToDownload, &["https://x.test/ntd.csv"], None),
            ],
        );
        assert_eq!(model_data_gaps(&r), (Vec::new(), Vec::new()));
        assert_eq!(
            check_data_gaps(&r),
            vec![
                (
                    "hpms data".to_string(),
                    "HTTP 503 from the server".to_string()
                ),
                (
                    "ntd data".to_string(),
                    "1 file(s) it needs are not in the data cache and could not be downloaded"
                        .to_string()
                ),
            ]
        );

        // The same failure in a model input stops the run.
        let r = report(
            false,
            vec![
                step("lodes", Failed, &[], Some("HTTP 503 from the server")),
                step("hpms", Failed, &[], Some("HTTP 503 from the server")),
            ],
        );
        let (missing, failed) = model_data_gaps(&r);
        assert!(missing.is_empty());
        assert_eq!(failed, vec!["lodes data: HTTP 503 from the server"]);

        // Offline on a cache that lacks both: the road file is listed as
        // missing, the count file is a notice. A file two steps need is
        // listed once.
        let r = report(
            true,
            vec![
                step("osm", ToDownload, &["https://x.test/roads.pbf"], None),
                step("gtfs", ToDownload, &["https://x.test/roads.pbf"], None),
                step("hpms", ToDownload, &["https://x.test/counts"], None),
            ],
        );
        let (missing, failed) = model_data_gaps(&r);
        assert_eq!(missing, vec!["file of osm (https://x.test/roads.pbf)"]);
        assert!(failed.is_empty());
        assert_eq!(
            check_data_gaps(&r),
            vec![(
                "hpms data".to_string(),
                "1 file(s) it needs are not in the data cache, and this run is offline".to_string()
            )]
        );
    }
}

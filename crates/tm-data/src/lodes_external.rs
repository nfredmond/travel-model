//! LODES flows from homes in the region to workplaces in other states.
//!
//! A state's LODES origin-destination files hold the jobs whose workplace is
//! in that state: the `main` part has the home in the state too, the `aux`
//! part has the home in another state (LODES 8.5 Technical Document,
//! "File Organization", OD, `[PART]`). [`DataSession::lodes`] reads the
//! region's own states, so it already has every job located in the region
//! and every in-state flow. Residents who work in *other* states appear only
//! in those states' `aux` files. [`DataSession::lodes_outbound`] reads every
//! other state's `aux` file for the same year (each is a few megabytes; the
//! 2024 California file is 1.8 MB) and keeps the flows whose home is in the
//! region. These flows inform both the boundary commute estimate and the
//! comparison with resident employment.
//!
//! A state that has no `aux` file for the year (LODES has no Michigan
//! workplace data after 2021, and none for Alaska after 2016) uses its latest
//! earlier year, with a notice; a state with none at all is listed as
//! missing. The residence area characteristics (RAC) total for the region
//! gives an independent total to check the sum against.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::county_change::with_crosswalk;
use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::hpms::merge_missing;
use crate::lodes::{
    JobType, LodesRegion, OdPart, OdTable, add_flows_with_one_code, read_lodes_od_csv_recoded,
};
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta, Severity};
use crate::region::{Region, STATES};
use crate::session::{ChecksumSpec, DataSession, FileSpec};
use crate::vintage::years_matching;

const LODES_ROOT: &str = "https://lehd.ces.census.gov/data/lodes/LODES8/";

/// What was read for one other state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboundState {
    /// Uppercase USPS code.
    pub usps: String,
    /// The year of the aux file read, or `None` when the state has none.
    pub year: Option<u16>,
    /// Jobs (S000) in the file with the home in the region.
    pub jobs_from_region: i64,
}

/// Flows from homes in the region to workplaces in other states.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LodesOutbound {
    /// The year asked for (the region's own LODES year).
    pub year: u16,
    pub job_type: JobType,
    /// Every state other than the region's, in USPS order.
    pub states: Vec<OutboundState>,
    /// Flows with the home in the region, part `Aux`, sorted by workplace
    /// then home.
    pub flows: OdTable,
}

impl LodesOutbound {
    /// Match the target year and job definition to the residence counts.
    /// A state may supply an older workplace file, recorded separately.
    pub fn validate_for(&self, job_type: JobType, year: u16) -> Result<()> {
        if self.job_type != job_type || self.year != year {
            return Err(DataError::Invalid(format!(
                "LODES study states use {} for {year} but outbound files target {} for {}.",
                job_type.code(),
                self.job_type.code(),
                self.year
            )));
        }
        if let Some(s) = self
            .states
            .iter()
            .find(|s| s.year.is_some_and(|y| y > year))
        {
            return Err(DataError::Invalid(format!(
                "The {} outbound file is newer than the LODES study year {year}.",
                s.usps
            )));
        }
        Ok(())
    }

    /// States read with an earlier year than asked for.
    pub fn earlier_years(&self) -> impl Iterator<Item = &OutboundState> {
        self.states
            .iter()
            .filter(move |s| s.year.is_some_and(|y| y != self.year))
    }
    /// States with no aux file at all.
    pub fn missing(&self) -> impl Iterator<Item = &OutboundState> {
        self.states.iter().filter(|s| s.year.is_none())
    }
    /// Jobs counted from files of the year asked for. These are part of the
    /// region's residence area characteristics (RAC) total for that year.
    pub fn jobs_same_year(&self) -> i64 {
        self.states
            .iter()
            .filter(|s| s.year == Some(self.year))
            .map(|s| s.jobs_from_region)
            .sum()
    }
    /// Jobs counted from an earlier year's file, for states with no
    /// workplace data in the year asked for. They are **not** part of the
    /// region's RAC total for that year (a state with no workplace data
    /// contributes no jobs to any other state's residence totals), so they
    /// must not be added to a share of that total.
    pub fn jobs_earlier_years(&self) -> i64 {
        self.earlier_years().map(|s| s.jobs_from_region).sum()
    }
}

/// The year to read for a state: the target if published, else the latest
/// earlier year, else none.
pub fn outbound_year(available: &BTreeSet<u16>, target: u16) -> Option<u16> {
    available.range(..=target).next_back().copied()
}

impl DataSession {
    /// Reads every other state's LODES `aux` origin-destination file for the
    /// year of `lodes` and keeps the flows whose home is in the region.
    pub fn lodes_outbound(
        &mut self,
        region: &Region,
        lodes: &LodesRegion,
    ) -> Result<LodesOutbound> {
        let (job_type, year) = lodes.commuting_basis()?;
        let jt = job_type.code();
        let own: BTreeSet<String> = region
            .states()
            .iter()
            .map(|s| s.usps().to_string())
            .collect();
        let others: Vec<(&str, &str)> = STATES
            .iter()
            .filter(|(_, u, _)| !own.contains(*u))
            .map(|(_, u, n)| (*u, *n))
            .collect();

        // 1. Every listing first, so an offline plan sees all missing
        //    listings at once.
        let mut avail: Vec<(String, String, BTreeSet<u16>, String)> = Vec::new();
        let mut errs = Vec::new();
        for (usps, name) in &others {
            let s = usps.to_ascii_lowercase();
            let url = format!("{LODES_ROOT}{s}/od/");
            match self.index_text(&url, &format!("LODES od listing for {name}"), Expect::Html) {
                Ok(l) => {
                    let ys = years_matching(&l.names(), &format!("{s}_od_aux_{jt}_"), ".csv.gz");
                    avail.push((usps.to_string(), name.to_string(), ys, l.describe()));
                }
                Err(DataError::Http { status: 404, .. }) => {
                    avail.push((usps.to_string(), name.to_string(), BTreeSet::new(), url));
                }
                Err(e @ DataError::MissingFromCache { .. }) => errs.push(e),
                Err(e) => return Err(e),
            }
        }
        merge_missing(errs)?;

        // 2. The files.
        let mut specs = Vec::new();
        let mut plan: Vec<(String, Option<u16>)> = Vec::new();
        for (usps, name, ys, listing) in &avail {
            let s = usps.to_ascii_lowercase();
            let Some(y) = outbound_year(ys, year) else {
                plan.push((usps.clone(), None));
                continue;
            };
            plan.push((usps.clone(), Some(y)));
            let stem = format!("{s}_od_aux_{jt}_{y}");
            let title = format!(
                "LODES origin-destination, aux (work in {name}, home in another state), {y}, {}",
                job_type.describe()
            );
            let method = if y == year {
                format!("the region's LODES year; listed at {listing}")
            } else {
                format!(
                    "fallback: {name} has no {year} aux file; {y} is the latest earlier year listed at {listing}"
                )
            };
            specs.push(FileSpec {
                dataset_id: format!("lodes8-od-aux-{s}-{jt}"),
                file_name: format!("{stem}.csv.gz"),
                url: format!("{LODES_ROOT}{s}/od/{stem}.csv.gz"),
                with_key: false,
                expect: Expect::Data,
                label: title.clone(),
                meta: DatasetMeta {
                    title,
                    publisher: CENSUS_PUBLISHER.into(),
                    license: CENSUS_TERMS.into(),
                    attribution: format!(
                        "U.S. Census Bureau, \"{stem},\" LEHD Origin-Destination Employment Statistics, \
                         https://lehd.ces.census.gov/data/lodes, accessed on {{accessed}}."
                    ),
                    vintage: y.to_string(),
                    vintage_method: method,
                },
                checksum: Some(ChecksumSpec {
                    url: format!("{LODES_ROOT}{s}/od/{stem}.csv.sha256sum"),
                    covers_gunzipped: true,
                }),
            });
        }
        // Other states' files name the region's home blocks by 2020 codes,
        // so a state whose county codes changed after 2020 is converted
        // here too.
        let files = self.ensure_files(&specs);
        let (files, xw) = with_crosswalk(files, self.code_crosswalk(region))?;

        // 3. Read, keeping homes in the region.
        let keep = |_w: &str, h: &str| region.contains_geoid(h);
        let mut flows = OdTable {
            columns: Vec::new(),
            flows: Vec::new(),
        };
        let mut states = Vec::new();
        let mut fi = 0;
        for (usps, y) in plan {
            let Some(y) = y else {
                states.push(OutboundState {
                    usps,
                    year: None,
                    jobs_from_region: 0,
                });
                continue;
            };
            let f = &files[fi];
            fi += 1;
            let file = std::fs::File::open(&f.path).map_err(|e| DataError::io(&f.path, &e))?;
            let rdr = csv::ReaderBuilder::new()
                .has_headers(true)
                .from_reader(flate2::read::GzDecoder::new(std::io::BufReader::new(file)));
            let mut t = read_lodes_od_csv_recoded(rdr, &f.path, OdPart::Aux, &xw, &keep)?;
            if !xw.is_empty() {
                t.flows.sort_by(|a, b| {
                    (&a.w_geocode, &a.h_geocode).cmp(&(&b.w_geocode, &b.h_geocode))
                });
                add_flows_with_one_code(&mut t.flows);
            }
            if flows.columns.is_empty() {
                flows.columns = t.columns.clone();
            } else if t.columns != flows.columns {
                return Err(DataError::parse(
                    f.path.display().to_string(),
                    "the file's columns differ from the other states' aux files",
                ));
            }
            let i = t
                .column("S000")
                .ok_or_else(|| DataError::parse(f.path.display().to_string(), "no S000 column"))?;
            let jobs: i64 = t.flows.iter().map(|x| x.values[i]).sum();
            flows.flows.extend(t.flows);
            states.push(OutboundState {
                usps,
                year: Some(y),
                jobs_from_region: jobs,
            });
        }
        flows
            .flows
            .sort_by(|a, b| (&a.w_geocode, &a.h_geocode).cmp(&(&b.w_geocode, &b.h_geocode)));
        let out = LodesOutbound {
            year,
            job_type,
            states,
            flows,
        };
        let earlier: Vec<String> = out
            .earlier_years()
            .map(|s| format!("{} ({})", s.usps, s.year.unwrap_or(0)))
            .collect();
        if !earlier.is_empty() {
            self.add_notice(
                "lodes8-outbound",
                Severity::Warning,
                format!(
                    "Residents who work in {} are counted from an earlier LODES year, because those states have no \
                     {year} workplace files.",
                    earlier.join(", ")
                ),
            );
        }
        let missing: Vec<String> = out.missing().map(|s| s.usps.clone()).collect();
        if !missing.is_empty() {
            self.add_notice(
                "lodes8-outbound",
                Severity::Warning,
                format!(
                    "LODES has no workplace flows at all for {}, so residents who work there are not counted.",
                    missing.join(", ")
                ),
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::NetworkMode;
    use crate::fetch::tests::Script;
    use crate::lodes::{Crosswalk, LodesState, LodesTable};
    use crate::region::{CountyFips, StateFips};
    use crate::session::tests::{session, temp_dir};

    #[test]
    fn year_rule() {
        let ys: BTreeSet<u16> = [2019, 2020, 2021].into_iter().collect();
        assert_eq!(outbound_year(&ys, 2024), Some(2021));
        assert_eq!(outbound_year(&ys, 2020), Some(2020));
        assert_eq!(outbound_year(&ys, 2018), None);
        assert_eq!(outbound_year(&BTreeSet::new(), 2024), None);
    }

    #[test]
    fn jobs_split_by_the_year_of_the_file() {
        let st = |u: &str, y: Option<u16>, j: i64| OutboundState {
            usps: u.into(),
            year: y,
            jobs_from_region: j,
        };
        let o = LodesOutbound {
            year: 2024,
            job_type: JobType::JT00,
            states: vec![
                st("AK", Some(2016), 15),
                st("MI", Some(2021), 4),
                st("NH", Some(2024), 356),
                st("NY", Some(2024), 1217),
                st("PR", None, 0),
            ],
            flows: OdTable {
                columns: vec![],
                flows: vec![],
            },
        };
        assert_eq!(o.jobs_same_year(), 1573);
        assert_eq!(o.jobs_earlier_years(), 19);
        assert_eq!(o.earlier_years().count(), 2);
        assert_eq!(o.missing().count(), 1);
    }

    fn empty_lodes() -> LodesRegion {
        let t = LodesTable {
            geocode_column: "w_geocode".into(),
            columns: vec!["C000".into()],
            rows: vec![],
            create_dates: vec![],
        };
        LodesRegion {
            states: vec![LodesState {
                state: StateFips::new("50").unwrap(),
                year: 2024,
                job_type: JobType::JT00,
                release_format: "8.5".into(),
                data_vintage: "x".into(),
                wac_blocks: t.clone(),
                wac_block_groups: t.clone(),
                rac_blocks: t.clone(),
                rac_block_groups: t,
                od: OdTable {
                    columns: vec!["S000".into()],
                    flows: vec![],
                },
                crosswalk: Crosswalk {
                    columns: vec![],
                    rows: vec![],
                },
            }],
        }
    }

    #[test]
    fn outbound_rejects_mixed_job_definitions_before_any_download() {
        let root = temp_dir("mixed-lodes");
        let region = Region::new(
            "t",
            [
                CountyFips::new("50", "007").unwrap(),
                CountyFips::new("33", "009").unwrap(),
            ],
        )
        .unwrap();
        let mut s = session(&Script::new(vec![]), &root, NetworkMode::Offline);
        let mut lodes = empty_lodes();
        let mut other = lodes.states[0].clone();
        other.state = StateFips::new("33").unwrap();
        other.job_type = JobType::JT01;
        other.year = 2021;
        lodes.states.push(other);
        assert_eq!(lodes.years(), "2021, 2024");
        let err = s.lodes_outbound(&region, &lodes).unwrap_err().to_string();
        assert!(err.contains("JT01") && err.contains("JT00"), "{err}");
        lodes.states[0].job_type = JobType::JT01;
        assert_eq!(lodes.job_type().unwrap(), JobType::JT01);
        let err = s.lodes_outbound(&region, &lodes).unwrap_err().to_string();
        assert!(err.contains("2021, 2024") && err.contains("JT01"), "{err}");
        lodes.states[0].year = 2021;
        assert_eq!(lodes.commuting_basis().unwrap(), (JobType::JT01, 2021));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn offline_reports_every_missing_listing_at_once() {
        let root = temp_dir("outbound");
        let region = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        let mut s = session(&Script::new(vec![]), &root, NetworkMode::Offline);
        match s.lodes_outbound(&region, &empty_lodes()).unwrap_err() {
            DataError::MissingFromCache { items } => {
                // 52 states and territories in the table, minus Vermont.
                assert_eq!(items.len(), 51);
                assert!(items.iter().any(|i| i.url.ends_with("/nh/od/")));
                assert!(!items.iter().any(|i| i.url.ends_with("/vt/od/")));
            }
            other => panic!("{other}"),
        }
        std::fs::remove_dir_all(&root).ok();
    }
}

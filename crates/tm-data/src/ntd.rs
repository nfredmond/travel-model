//! FTA National Transit Database (NTD) annual service data, for the model's
//! transit check: unlinked passenger trips (boardings) by agency, mode, and
//! time period, and the reporter agency list used to decide which agencies
//! serve a region.
//!
//! Both come from `data.transportation.gov` (Socrata) with no key. Dataset
//! IDs are not hard-coded: the site's catalog is searched for "NTD Annual
//! Data - Service (by Mode and Time Period)" and "<year> NTD Annual Data -
//! Reporter Agency Information", and the newest report year is read from the
//! service dataset itself.
//!
//! **How an agency is matched to a region.** An agency is counted when the
//! point FTA geocodes from its reporting address lies inside one of the
//! region's counties (TIGER/Line county boundaries). The rule is simple and
//! checkable, and it is shown to the planner with each agency's service area
//! population, because an agency can be based in the region and run service
//! outside it, and an agency based outside can run service into it.
//! Agencies based outside the region are listed beside the matches as
//! "not counted", so the planner can judge them, when they report the same
//! primary urbanized area as a counted agency or are based within
//! [`NTD_NEARBY_M`] (10 miles) of the region. The reporter list is read for
//! the whole country, not the region's states, because a region's main
//! operator can be based across a state line.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::geo::RegionShape;
use crate::hpms::enc;
use crate::provenance::{DatasetMeta, Severity};
use crate::region::{LonLat, Region};
use crate::session::{DataSession, FileSpec};
use crate::tiger::TigerLayer;
use crate::vintage::YearChoice;

const SITE: &str = "https://data.transportation.gov";
/// Publisher shown in the ledger.
pub const NTD_PUBLISHER: &str =
    "U.S. Department of Transportation, Federal Transit Administration (National Transit Database)";
/// An agency based outside the region is listed (not counted) when its
/// reporting address is within this distance of the region: 10 miles, in
/// meters. An engineering choice for this app, not a published value.
pub const NTD_NEARBY_M: f64 = 16_093.44;
/// The most rows asked for in one query. A reply with exactly this many rows
/// may be cut short, and is refused.
pub const NTD_ROW_LIMIT: usize = 50_000;
const SERVICE_TITLE: &str = "NTD Annual Data - Service (by Mode and Time Period)";
const AGENCY_TITLE: &str = "NTD Annual Data - Reporter Agency Information";

/// One NTD reporter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NtdAgency {
    pub ntd_id: String,
    pub name: String,
    pub acronym: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub reporter_type: Option<String>,
    pub reporting_module: Option<String>,
    pub organization_type: Option<String>,
    pub uza_code: Option<String>,
    pub uza_name: Option<String>,
    pub service_area_sq_miles: Option<f64>,
    pub service_area_population: Option<f64>,
    /// FTA's geocoded point for the reporting address.
    pub location: Option<LonLat>,
}

/// One row of annual service data: an agency, mode, type of service, and
/// time period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NtdServiceRow {
    pub ntd_id: String,
    pub agency: String,
    pub report_year: u16,
    /// NTD mode code, for example `MB`.
    pub mode: String,
    pub mode_name: Option<String>,
    /// `DO` directly operated, `PT` purchased transportation, and others.
    pub type_of_service: String,
    /// For example `Annual Total` or `Average Typical Weekday`.
    pub time_period: String,
    /// Unlinked passenger trips (boardings).
    pub upt: Option<i64>,
    /// FTA's flag that the value is questionable, as published.
    pub upt_questionable: Option<String>,
    pub days_operated: Option<i64>,
}

/// Why an agency is listed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NtdMatchRule {
    /// The geocoded reporting address is inside a region county.
    HeadquartersInRegion,
    /// Based outside the region, with the same primary urbanized area as a
    /// matched agency. Shown, not counted.
    SameUrbanizedAreaOutside,
    /// Based outside the region, within [`NTD_NEARBY_M`] of it. Shown, not
    /// counted.
    NearRegionOutside,
}

impl NtdMatchRule {
    pub fn describe(&self) -> &'static str {
        match self {
            NtdMatchRule::HeadquartersInRegion => {
                "counted: FTA's geocoded reporting address is inside the region"
            }
            NtdMatchRule::SameUrbanizedAreaOutside => {
                "not counted: based outside the region, but reports the same primary urbanized area as a counted agency"
            }
            NtdMatchRule::NearRegionOutside => {
                "not counted: based outside the region, within 10 miles of it"
            }
        }
    }
}

/// An agency listed for the region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NtdAgencyMatch {
    pub agency: NtdAgency,
    pub rule: NtdMatchRule,
}

/// NTD for a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NtdRegion {
    pub report_year: u16,
    /// Year of the agency list used (equal to `report_year` unless that
    /// year's list is not published).
    pub agency_list_year: u16,
    /// Counted agencies first, then nearby ones, each sorted by NTD ID.
    pub agencies: Vec<NtdAgencyMatch>,
    /// Service rows for every listed agency, sorted.
    pub service: Vec<NtdServiceRow>,
    /// Reporters in the region's states with no geocoded address, which the
    /// rule cannot place.
    pub unplaced: Vec<NtdAgency>,
    pub service_dataset: String,
    pub agency_dataset: String,
}

impl NtdRegion {
    pub fn counted(&self) -> impl Iterator<Item = &NtdAgency> {
        self.agencies
            .iter()
            .filter(|m| m.rule == NtdMatchRule::HeadquartersInRegion)
            .map(|m| &m.agency)
    }
}

/// A dataset found in the site's catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
}

/// True for a Socrata dataset ID: four lowercase letters or digits, a
/// hyphen, and four more (`wwdp-t4re`).
pub fn is_dataset_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 9
        && b[4] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// Errors when a reply holds exactly [`NTD_ROW_LIMIT`] rows, the sign that
/// the server cut it short.
fn not_truncated(json: &str, what: &str) -> Result<()> {
    if rows(json, what)?.len() >= NTD_ROW_LIMIT {
        return Err(DataError::parse(
            what,
            format!(
                "the reply holds {NTD_ROW_LIMIT} rows, the most one query returns, so rows may be missing"
            ),
        ));
    }
    Ok(())
}

/// Datasets in a Socrata catalog reply whose name ends with `suffix`
/// (ignoring case), from a transportation.gov domain, in reply order.
pub fn parse_catalog(json: &str, suffix: &str) -> Result<Vec<CatalogEntry>> {
    let v: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| DataError::parse("data.transportation.gov catalog", e.to_string()))?;
    let results = v
        .get("results")
        .and_then(|r| r.as_array())
        .ok_or_else(|| DataError::parse("data.transportation.gov catalog", "no results array"))?;
    let suffix = suffix.to_ascii_lowercase();
    let mut out = Vec::new();
    for r in results {
        let res = r.get("resource");
        let domain = r
            .get("metadata")
            .and_then(|m| m.get("domain"))
            .and_then(|d| d.as_str())
            .unwrap_or("");
        let (Some(id), Some(name), Some(kind)) = (
            res.and_then(|x| x.get("id")).and_then(|x| x.as_str()),
            res.and_then(|x| x.get("name")).and_then(|x| x.as_str()),
            res.and_then(|x| x.get("type")).and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        // The ID goes into request URLs, so only the Socrata form is accepted.
        if kind == "dataset"
            && is_dataset_id(id)
            && (domain == "transportation.gov" || domain.ends_with(".transportation.gov"))
            && name.trim().to_ascii_lowercase().ends_with(&suffix)
        {
            out.push(CatalogEntry {
                id: id.to_string(),
                name: name.trim().to_string(),
            });
        }
    }
    Ok(out)
}

/// The agency list for each year: `<year> NTD Annual Data - Reporter Agency
/// Information`.
pub fn agency_lists(entries: &[CatalogEntry]) -> BTreeMap<u16, CatalogEntry> {
    let mut out = BTreeMap::new();
    for e in entries {
        let head = e.name.split_whitespace().next().unwrap_or("");
        if head.len() == 4
            && let Ok(y) = head.parse::<u16>()
        {
            out.entry(y).or_insert_with(|| e.clone());
        }
    }
    out
}

fn s_of(v: &serde_json::Value, k: &str) -> Option<String> {
    match v.get(k)? {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn i_of(v: &serde_json::Value, k: &str) -> Option<i64> {
    s_of(v, k).and_then(|s| {
        s.parse::<i64>().ok().or_else(|| {
            s.parse::<f64>()
                .ok()
                .filter(|f| f.fract() == 0.0)
                .map(|f| f as i64)
        })
    })
}

fn f_of(v: &serde_json::Value, k: &str) -> Option<f64> {
    s_of(v, k).and_then(|s| s.replace(',', "").parse::<f64>().ok())
}

fn rows(json: &str, what: &str) -> Result<Vec<serde_json::Value>> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| DataError::parse(what, e.to_string()))?;
    match v {
        serde_json::Value::Array(a) => Ok(a),
        other => Err(DataError::parse(
            what,
            format!(
                "expected a list of rows, found {}",
                other.to_string().chars().take(200).collect::<String>()
            ),
        )),
    }
}

/// Parses agency rows. Duplicate NTD IDs (one row per urbanized area an
/// agency reports) keep the first row.
pub fn parse_agencies(json: &str) -> Result<Vec<NtdAgency>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for r in rows(json, "NTD reporter agency information")? {
        let Some(id) = s_of(&r, "ntd_id") else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let location = r
            .get("street_address_geo_reference")
            .and_then(|g| g.get("coordinates"))
            .and_then(|c| c.as_array())
            .and_then(|c| {
                match (
                    c.first().and_then(|x| x.as_f64()),
                    c.get(1).and_then(|y| y.as_f64()),
                ) {
                    (Some(lon), Some(lat)) => Some(LonLat { lon, lat }),
                    _ => None,
                }
            });
        out.push(NtdAgency {
            name: s_of(&r, "agency_name").unwrap_or_else(|| id.clone()),
            ntd_id: id,
            acronym: s_of(&r, "reporter_acronym"),
            city: s_of(&r, "city"),
            state: s_of(&r, "state"),
            reporter_type: s_of(&r, "reporter_type"),
            reporting_module: s_of(&r, "reporting_module"),
            organization_type: s_of(&r, "organization_type"),
            uza_code: s_of(&r, "primary_uza_uace_code"),
            uza_name: s_of(&r, "uza_name"),
            service_area_sq_miles: f_of(&r, "service_area_sq_miles"),
            service_area_population: f_of(&r, "service_area_pop"),
            location,
        });
    }
    out.sort_by(|a, b| a.ntd_id.cmp(&b.ntd_id));
    Ok(out)
}

/// Parses service rows, sorted by agency, mode, type of service, period.
pub fn parse_service(json: &str) -> Result<Vec<NtdServiceRow>> {
    let mut out = Vec::new();
    for r in rows(json, "NTD annual service data")? {
        let (Some(id), Some(mode), Some(tos), Some(period), Some(year)) = (
            s_of(&r, "_5_digit_ntd_id"),
            s_of(&r, "mode"),
            s_of(&r, "type_of_service"),
            s_of(&r, "time_period"),
            i_of(&r, "report_year").and_then(|y| u16::try_from(y).ok()),
        ) else {
            continue;
        };
        out.push(NtdServiceRow {
            agency: s_of(&r, "agency").unwrap_or_else(|| id.clone()),
            ntd_id: id,
            report_year: year,
            mode,
            mode_name: s_of(&r, "mode_name"),
            type_of_service: tos,
            time_period: period,
            upt: i_of(&r, "unlinked_passenger_trips_upt"),
            upt_questionable: s_of(&r, "unlinked_passenger_trips_questionable"),
            days_operated: i_of(&r, "days_of_service_operated"),
        });
    }
    out.sort_by(|a, b| {
        (
            &a.ntd_id,
            &a.mode,
            &a.type_of_service,
            &a.time_period,
            a.upt,
        )
            .cmp(&(
                &b.ntd_id,
                &b.mode,
                &b.type_of_service,
                &b.time_period,
                b.upt,
            ))
    });
    Ok(out)
}

/// Applies the matching rule. `inside` says whether a point is inside the
/// region; `near` says whether a point outside it is within
/// [`NTD_NEARBY_M`] of it.
///
/// - Counted: the reporting address is inside the region.
/// - Listed, not counted: based outside the region, and either reporting the
///   same primary urbanized area as a counted agency (in any state) or based
///   within [`NTD_NEARBY_M`] of the region. The second test is what lists an
///   agency for a region that has no agency of its own, or whose main
///   operator is based across a state line.
pub fn match_agencies(
    agencies: &[NtdAgency],
    inside: &dyn Fn(LonLat) -> bool,
    near: &dyn Fn(LonLat) -> bool,
) -> (Vec<NtdAgencyMatch>, Vec<NtdAgency>) {
    let mut counted = Vec::new();
    let mut unplaced = Vec::new();
    let mut outside = Vec::new();
    for a in agencies {
        match a.location {
            Some(p) if inside(p) => counted.push(a.clone()),
            Some(_) => outside.push(a.clone()),
            None => unplaced.push(a.clone()),
        }
    }
    let uzas: BTreeSet<&str> = counted
        .iter()
        .filter_map(|a| a.uza_code.as_deref())
        .filter(|c| !is_non_uza(c))
        .collect();
    let mut out: Vec<NtdAgencyMatch> = counted
        .iter()
        .map(|a| NtdAgencyMatch {
            agency: a.clone(),
            rule: NtdMatchRule::HeadquartersInRegion,
        })
        .collect();
    for a in outside {
        let rule = if a.uza_code.as_deref().is_some_and(|c| uzas.contains(c)) {
            NtdMatchRule::SameUrbanizedAreaOutside
        } else if a.location.is_some_and(near) {
            NtdMatchRule::NearRegionOutside
        } else {
            continue;
        };
        out.push(NtdAgencyMatch { agency: a, rule });
    }
    out.sort_by(|a, b| (&a.rule, &a.agency.ntd_id).cmp(&(&b.rule, &b.agency.ntd_id)));
    (out, unplaced)
}

/// NTD codes a state's non-urbanized remainder with a code below 100 (for
/// example `00050`, "Vermont Non-UZA"); those are not urbanized areas.
fn is_non_uza(code: &str) -> bool {
    code.parse::<u32>().map(|c| c < 100).unwrap_or(false)
}

impl DataSession {
    fn ntd_catalog(&mut self, query: &str, suffix: &str) -> Result<Vec<CatalogEntry>> {
        let url = format!("{SITE}/api/catalog/v1?q={}&limit=100", enc(query));
        let t = self.index_text(
            &url,
            &format!("data.transportation.gov catalog search for {query}"),
            Expect::Json,
        )?;
        parse_catalog(&t.text, suffix)
    }

    /// The dataset's license and last update, from its metadata.
    fn ntd_view(&mut self, id: &str) -> Result<(String, String)> {
        let url = format!("{SITE}/api/views/{id}.json");
        let t = self.index_text(
            &url,
            &format!("metadata for data.transportation.gov dataset {id}"),
            Expect::Json,
        )?;
        let v: serde_json::Value = serde_json::from_str(&t.text)
            .map_err(|e| DataError::parse(url.clone(), e.to_string()))?;
        let license = v
            .get("license")
            .and_then(|l| l.get("name"))
            .and_then(|n| n.as_str())
            .map(|n| format!("{n} (as stated in the dataset's metadata at {SITE}/d/{id})"))
            .unwrap_or_else(|| "not stated in the dataset's metadata".into());
        let updated = v
            .get("rowsUpdatedAt")
            .and_then(|u| u.as_i64())
            .map(crate::utc::format_rfc3339)
            .unwrap_or_else(|| "unknown".into());
        Ok((license, updated))
    }

    /// NTD annual service data and the national reporter list, with agencies
    /// matched to the region (see the module notes).
    pub fn ntd(&mut self, region: &Region, year: YearChoice) -> Result<NtdRegion> {
        let counties = self.tiger_boundaries(TigerLayer::County, region, YearChoice::Latest)?;
        let shape = RegionShape::from_boundaries(&counties, 0.0)?;
        let wide = RegionShape::from_boundaries(&counties, NTD_NEARBY_M)?;
        self.ntd_matched(region, year, &|p| shape.in_polygon(p), &|p| {
            wide.contains(p)
        })
    }

    /// [`DataSession::ntd`] with the two geographic tests supplied: `inside`
    /// (the reporting address is in the region) and `near` (it is within
    /// [`NTD_NEARBY_M`] of the region).
    pub fn ntd_matched(
        &mut self,
        region: &Region,
        year: YearChoice,
        inside: &dyn Fn(LonLat) -> bool,
        near: &dyn Fn(LonLat) -> bool,
    ) -> Result<NtdRegion> {
        // 1. Find the datasets.
        let services = self.ntd_catalog(SERVICE_TITLE, SERVICE_TITLE)?;
        let svc = services
            .first()
            .cloned()
            .ok_or_else(|| DataError::VintageNotFound {
                what: format!("the \"{SERVICE_TITLE}\" dataset"),
                looked_in: format!("{SITE}/api/catalog/v1"),
            })?;
        let lists = agency_lists(&self.ntd_catalog(AGENCY_TITLE, AGENCY_TITLE)?);

        // 2. Report year.
        let y = match year {
            YearChoice::Year(y) => y,
            YearChoice::Latest => {
                let url = format!(
                    "{SITE}/resource/{}.json?$select={}",
                    svc.id,
                    enc("max(report_year) as y")
                );
                let t = self.index_text(&url, "newest NTD report year", Expect::Json)?;
                let r = rows(&t.text, "newest NTD report year")?;
                r.first()
                    .and_then(|r| i_of(r, "y"))
                    .and_then(|y| u16::try_from(y).ok())
                    .ok_or_else(|| DataError::parse(url, "no report year in the reply"))?
            }
        };
        let (list_year, list) = lists
            .range(..=y)
            .next_back()
            .map(|(k, v)| (*k, v.clone()))
            .ok_or_else(|| DataError::VintageNotFound {
                what: format!("an NTD reporter agency list for {y} or earlier"),
                looked_in: format!("{SITE}/api/catalog/v1"),
            })?;
        if list_year != y {
            self.add_notice(
                "ntd-agencies",
                Severity::Warning,
                format!(
                    "NTD service data are for report year {y}, but the newest reporter agency list is for \
                     {list_year}; agencies new in {y} cannot be placed."
                ),
            );
        }
        let (svc_license, svc_updated) = self.ntd_view(&svc.id)?;
        let (ag_license, ag_updated) = self.ntd_view(&list.id)?;

        // 3. The national agency list. A region's operator can be based in
        //    another state (WMATA reports from Washington, DC, and serves
        //    Virginia and Maryland), so the list is not cut to the region's
        //    states.
        let agency_spec = FileSpec {
            dataset_id: "ntd-agencies".into(),
            file_name: format!("ntd_agencies_{list_year}_us.json"),
            url: format!(
                "{SITE}/resource/{}.json?$order=ntd_id&$limit={NTD_ROW_LIMIT}",
                list.id
            ),
            with_key: false,
            expect: Expect::Json,
            label: format!("NTD reporter agencies, {list_year}"),
            meta: DatasetMeta {
                title: format!("{} ({}), every reporter", list.name, list.id),
                publisher: NTD_PUBLISHER.into(),
                license: ag_license,
                attribution: format!(
                    "Federal Transit Administration, National Transit Database, \"{}\", data.transportation.gov \
                     dataset {} (rows updated {ag_updated}), accessed {{accessed}}.",
                    list.name, list.id
                ),
                vintage: list_year.to_string(),
                vintage_method: format!(
                    "the reporter list for {list_year}, the newest list for report year {y} or earlier in the {SITE} catalog"
                ),
            },
            checksum: None,
        };
        let files = self.ensure_files(&[agency_spec])?;
        let text = std::fs::read_to_string(&files[0].path)
            .map_err(|e| DataError::io(&files[0].path, &e))?;
        not_truncated(&text, "NTD reporter agency information")?;
        let agencies = parse_agencies(&text)?;

        // 4. Match.
        let (matched, unplaced_all) = match_agencies(&agencies, inside, near);
        let own: BTreeSet<String> = region
            .states()
            .iter()
            .map(|s| s.usps().to_string())
            .collect();
        // Reporters with no geocoded address are reported only for the
        // region's own states; elsewhere they are too many to be useful.
        let unplaced: Vec<NtdAgency> = unplaced_all
            .into_iter()
            .filter(|a| a.state.as_deref().is_some_and(|s| own.contains(s)))
            .collect();

        // 5. Service rows for the region's states and the states of every
        //    listed agency.
        let mut states = own.clone();
        for m in &matched {
            if let Some(s) = m.agency.state.as_deref()
                && s.len() == 2
                && s.bytes().all(|b| b.is_ascii_uppercase())
            {
                states.insert(s.to_string());
            }
        }
        let quoted: Vec<String> = states.iter().map(|s| format!("'{s}'")).collect();
        let tag: Vec<String> = states.iter().map(|s| s.to_ascii_lowercase()).collect();
        let tag = tag.join("-");
        let method = match year {
            YearChoice::Year(_) => format!("report year {y} set by the caller (override)"),
            YearChoice::Latest => format!(
                "newest report year in dataset {} (\"{}\"), found through the {SITE} catalog",
                svc.id, svc.name
            ),
        };
        let service_spec = FileSpec {
            dataset_id: "ntd-service".into(),
            file_name: format!("ntd_service_{y}_{tag}.json"),
            url: format!(
                "{SITE}/resource/{}.json?$where={}&$order={}&$limit={NTD_ROW_LIMIT}",
                svc.id,
                // `report_year` is a text column in this dataset, so the year is quoted.
                enc(&format!(
                    "report_year='{y}' AND state in({})",
                    quoted.join(",")
                )),
                enc("_5_digit_ntd_id,mode,type_of_service,time_period")
            ),
            with_key: false,
            expect: Expect::Json,
            label: format!("NTD annual service data, {y}"),
            meta: DatasetMeta {
                title: format!(
                    "{} ({}), report year {y}, reporters in {}",
                    svc.name,
                    svc.id,
                    tag.to_ascii_uppercase()
                ),
                publisher: NTD_PUBLISHER.into(),
                license: svc_license,
                attribution: format!(
                    "Federal Transit Administration, National Transit Database, \"{}\", data.transportation.gov \
                     dataset {} (rows updated {svc_updated}), accessed {{accessed}}.",
                    svc.name, svc.id
                ),
                vintage: y.to_string(),
                vintage_method: method,
            },
            checksum: None,
        };
        let files = self.ensure_files(&[service_spec])?;
        let text = std::fs::read_to_string(&files[0].path)
            .map_err(|e| DataError::io(&files[0].path, &e))?;
        not_truncated(&text, "NTD annual service data")?;
        let service_all = parse_service(&text)?;
        let ids: BTreeSet<&str> = matched.iter().map(|m| m.agency.ntd_id.as_str()).collect();
        let service: Vec<NtdServiceRow> = service_all
            .into_iter()
            .filter(|r| ids.contains(r.ntd_id.as_str()))
            .collect();
        if !unplaced.is_empty() {
            let names: Vec<String> = unplaced
                .iter()
                .map(|a| format!("{} ({})", a.name, a.ntd_id))
                .collect();
            self.add_notice(
                "ntd-agencies",
                Severity::Info,
                format!(
                    "{} NTD reporter(s) in the region's states have no geocoded address, so the app cannot tell \
                     whether they are based in the region: {}.",
                    unplaced.len(),
                    names.join("; ")
                ),
            );
        }
        Ok(NtdRegion {
            report_year: y,
            agency_list_year: list_year,
            agencies: matched,
            service,
            unplaced,
            service_dataset: format!("{} ({})", svc.name, svc.id),
            agency_dataset: format!("{} ({})", list.name, list.id),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"{"results":[
      {"resource":{"id":"aaaa-1111","name":"2022 - 2025 NTD Annual Data - Service (by Mode and Time Period)","type":"dataset"},
       "metadata":{"domain":"datahub.transportation.gov"}},
      {"resource":{"id":"bbbb-2222","name":"2025 NTD Annual Data - Reporter Agency Information","type":"dataset"},
       "metadata":{"domain":"data.transportation.gov"}},
      {"resource":{"id":"cccc-3333","name":"2024 NTD Annual Data - Reporter Agency Information","type":"dataset"},
       "metadata":{"domain":"data.transportation.gov"}},
      {"resource":{"id":"dddd-4444","name":"2025 NTD Annual Data - Reporter Agency Information","type":"story"},
       "metadata":{"domain":"data.transportation.gov"}},
      {"resource":{"id":"eeee-5555","name":"2025 NTD Annual Data - Reporter Agency Information","type":"dataset"},
       "metadata":{"domain":"data.example.org"}}]}"#;

    #[test]
    fn catalog_and_lists() {
        let s = parse_catalog(CATALOG, SERVICE_TITLE).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].id, "aaaa-1111");
        let l = agency_lists(&parse_catalog(CATALOG, AGENCY_TITLE).unwrap());
        assert_eq!(l.keys().copied().collect::<Vec<_>>(), vec![2024, 2025]);
        assert_eq!(l[&2025].id, "bbbb-2222");
    }

    const AGENCIES: &str = r#"[
      {"ntd_id":"10066","agency_name":"City Transit","city":"Burlington","state":"VT","primary_uza_uace_code":"11755",
       "uza_name":"Burlington, VT","service_area_pop":"292211","street_address_geo_reference":{"type":"Point","coordinates":[-73.22,44.45]}},
      {"ntd_id":"10066","agency_name":"City Transit","primary_uza_uace_code":"99999"},
      {"ntd_id":"11246","agency_name":"State DOT","city":"Barre","state":"VT","primary_uza_uace_code":"11755",
       "street_address_geo_reference":{"type":"Point","coordinates":[-72.5,44.2]}},
      {"ntd_id":"10154","agency_name":"Rural Transit","city":"Rutland","state":"VT","primary_uza_uace_code":"00050",
       "street_address_geo_reference":{"type":"Point","coordinates":[-72.97,43.6]}},
      {"ntd_id":"10174","agency_name":"Nonprofit","city":"South Burlington","state":"VT","primary_uza_uace_code":"00050",
       "street_address_geo_reference":{"type":"Point","coordinates":[-73.17,44.46]}},
      {"ntd_id":"10200","agency_name":"No Address","state":"VT"}]"#;

    #[test]
    fn matching_rule() {
        let a = parse_agencies(AGENCIES).unwrap();
        assert_eq!(a.len(), 5);
        assert_eq!(a[0].ntd_id, "10066");
        assert_eq!(a[0].uza_code.as_deref(), Some("11755"));
        assert_eq!(a[0].service_area_population, Some(292211.0));
        // "Inside" is a box around Burlington.
        let inside = |p: LonLat| p.lon < -73.0 && p.lat > 44.3;
        let (m, unplaced) = match_agencies(&a, &inside, &|_| false);
        let got: Vec<(&str, &NtdMatchRule)> = m
            .iter()
            .map(|x| (x.agency.ntd_id.as_str(), &x.rule))
            .collect();
        assert_eq!(
            got,
            vec![
                ("10066", &NtdMatchRule::HeadquartersInRegion),
                ("10174", &NtdMatchRule::HeadquartersInRegion),
                // Same urbanized area as 10066, based outside: listed, not counted.
                ("11246", &NtdMatchRule::SameUrbanizedAreaOutside),
            ]
        );
        // 10154 shares only the non-urbanized code 00050 with 10174, so it is not listed.
        assert_eq!(unplaced.len(), 1);
        assert_eq!(unplaced[0].ntd_id, "10200");
    }

    /// Review finding 6: an agency based outside the region is listed when
    /// it is within 10 miles, even with no counted agency and even in
    /// another state. It is never counted.
    #[test]
    fn agencies_outside_the_region_are_listed_by_distance() {
        let a = parse_agencies(AGENCIES).unwrap();
        // Nothing is inside; "near" is a box that holds Burlington and South Burlington.
        let near = |p: LonLat| p.lon < -73.0 && p.lat > 44.3;
        let (m, _) = match_agencies(&a, &|_| false, &near);
        let got: Vec<(&str, &NtdMatchRule)> = m
            .iter()
            .map(|x| (x.agency.ntd_id.as_str(), &x.rule))
            .collect();
        assert_eq!(
            got,
            vec![
                ("10066", &NtdMatchRule::NearRegionOutside),
                ("10174", &NtdMatchRule::NearRegionOutside),
            ]
        );
        assert!(
            NtdMatchRule::NearRegionOutside
                .describe()
                .starts_with("not counted")
        );
        // The same urbanized area takes precedence over distance.
        let inside = |p: LonLat| p.lon < -73.2 && p.lat > 44.3;
        let (m, _) = match_agencies(&a, &inside, &|_| true);
        let rule = |id: &str| {
            m.iter()
                .find(|x| x.agency.ntd_id == id)
                .unwrap()
                .rule
                .clone()
        };
        assert_eq!(rule("10066"), NtdMatchRule::HeadquartersInRegion);
        assert_eq!(rule("11246"), NtdMatchRule::SameUrbanizedAreaOutside);
        assert_eq!(rule("10154"), NtdMatchRule::NearRegionOutside);
    }

    #[test]
    fn dataset_ids_and_cut_replies() {
        assert!(is_dataset_id("wwdp-t4re"));
        for bad in [
            "wwdp-t4r",
            "wwdpt4re1",
            "WWDP-T4RE",
            "ww/p-t4re",
            "wwdp-t4re?x",
            "../.-....",
        ] {
            assert!(!is_dataset_id(bad), "{bad}");
        }
        // A catalog entry with a malformed ID is skipped.
        let j = r#"{"results":[{"resource":{"id":"../../x","name":"NTD Annual Data - Service (by Mode and Time Period)","type":"dataset"},
          "metadata":{"domain":"data.transportation.gov"}},
          {"resource":{"id":"abcd-1234","name":"NTD Annual Data - Service (by Mode and Time Period)","type":"dataset"},
          "metadata":{"domain":"nottransportation.gov"}}]}"#;
        assert!(parse_catalog(j, SERVICE_TITLE).unwrap().is_empty());
        assert!(not_truncated("[{},{}]", "t").is_ok());
        let full = format!("[{}]", vec!["{}"; NTD_ROW_LIMIT].join(","));
        let e = not_truncated(&full, "NTD test").unwrap_err().to_string();
        assert!(e.contains("rows may be missing"), "{e}");
    }

    /// Review finding 6, through the session: the agency list is read for
    /// the whole country, and service rows for every listed agency's state.
    #[test]
    fn the_national_list_is_read_and_agencies_across_a_state_line_are_listed() {
        use crate::cache::NetworkMode;
        use crate::fetch::tests::{Script, ok};
        use crate::region::CountyFips;
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("ntd");
        let region = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        let agencies = r#"[
          {"ntd_id":"10066","agency_name":"City Transit","city":"Burlington","state":"VT","primary_uza_uace_code":"11755",
           "street_address_geo_reference":{"type":"Point","coordinates":[-73.22,44.45]}},
          {"ntd_id":"10200","agency_name":"No Address VT","state":"VT"},
          {"ntd_id":"20999","agency_name":"Lake Transit","city":"Plattsburgh","state":"NY","primary_uza_uace_code":"00036",
           "street_address_geo_reference":{"type":"Point","coordinates":[-73.45,44.69]}},
          {"ntd_id":"30030","agency_name":"Metro","city":"Washington","state":"DC","primary_uza_uace_code":"11755",
           "street_address_geo_reference":{"type":"Point","coordinates":[-77.02,38.88]}},
          {"ntd_id":"40040","agency_name":"Far Bus","city":"Albany","state":"NY","primary_uza_uace_code":"00970",
           "street_address_geo_reference":{"type":"Point","coordinates":[-73.75,42.65]}},
          {"ntd_id":"50500","agency_name":"No Address CA","state":"CA"}]"#;
        let svc = |id: &str, upt: &str| {
            format!(
                r#"{{"_5_digit_ntd_id":"{id}","agency":"a","report_year":"2025","mode":"MB","type_of_service":"DO",
                "time_period":"Annual Total","unlinked_passenger_trips_upt":"{upt}"}}"#
            )
        };
        let service = format!(
            "[{},{},{},{}]",
            svc("10066", "100"),
            svc("20999", "200"),
            svc("30030", "300"),
            svc("40040", "400")
        );
        let view =
            br#"{"license":{"name":"Public Domain U.S. Government"},"rowsUpdatedAt":1790000000}"#;
        let script = Script::new(vec![
            ok(200, vec![], CATALOG.as_bytes()),
            ok(200, vec![], CATALOG.as_bytes()),
            ok(200, vec![], br#"[{"y":"2025"}]"#),
            ok(200, vec![], view),
            ok(200, vec![], view),
            ok(200, vec![], agencies.as_bytes()),
            ok(200, vec![], service.as_bytes()),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let inside = |p: LonLat| p.lon > -73.3 && p.lon < -73.0 && p.lat > 44.3 && p.lat < 44.6;
        let near = |p: LonLat| p.lon > -73.6 && p.lon < -72.9 && p.lat > 44.2 && p.lat < 44.8;
        let r = s
            .ntd_matched(&region, YearChoice::Latest, &inside, &near)
            .unwrap();
        let got: Vec<(&str, &NtdMatchRule)> = r
            .agencies
            .iter()
            .map(|x| (x.agency.ntd_id.as_str(), &x.rule))
            .collect();
        assert_eq!(
            got,
            vec![
                ("10066", &NtdMatchRule::HeadquartersInRegion),
                // Based in Washington, DC, with the counted agency's urbanized area.
                ("30030", &NtdMatchRule::SameUrbanizedAreaOutside),
                // Based across the lake in New York, inside the 10-mile test.
                ("20999", &NtdMatchRule::NearRegionOutside),
            ]
        );
        assert_eq!(r.counted().count(), 1);
        let ids: Vec<&str> = r.service.iter().map(|x| x.ntd_id.as_str()).collect();
        assert_eq!(ids, vec!["10066", "20999", "30030"]);
        // Reporters with no address are named only for the region's states.
        let un: Vec<&str> = r.unplaced.iter().map(|a| a.ntd_id.as_str()).collect();
        assert_eq!(un, vec!["10200"]);
        let reqs = script.requests();
        assert_eq!(reqs.len(), 7);
        assert!(
            reqs[5]
                .url
                .ends_with("/resource/bbbb-2222.json?$order=ntd_id&$limit=50000"),
            "{}",
            reqs[5].url
        );
        assert!(!reqs[5].url.contains("state"), "{}", reqs[5].url);
        assert!(
            reqs[6]
                .url
                .contains("state%20in%28%27DC%27%2C%27NY%27%2C%27VT%27%29"),
            "{}",
            reqs[6].url
        );
        assert!(
            reqs[6].url.contains("report_year%3D%272025%27"),
            "{}",
            reqs[6].url
        );
        assert_eq!((r.report_year, r.agency_list_year), (2025, 2025));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn service_rows() {
        let j = r#"[
          {"_5_digit_ntd_id":"10066","agency":"City Transit","report_year":"2025","mode":"MB","mode_name":"Bus",
           "type_of_service":"DO","time_period":"Average Typical Weekday","unlinked_passenger_trips_upt":"7528","days_of_service_operated":"255"},
          {"_5_digit_ntd_id":"10066","agency":"City Transit","report_year":"2025","mode":"CB","type_of_service":"DO",
           "time_period":"Average Weekday - AM Peak"},
          {"agency":"bad row"}]"#;
        let r = parse_service(j).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].mode, "CB");
        assert_eq!(r[0].upt, None);
        assert_eq!(r[1].upt, Some(7528));
        assert_eq!(r[1].days_operated, Some(255));
        assert!(parse_service("{}").is_err());
    }
}

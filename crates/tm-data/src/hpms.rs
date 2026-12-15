//! FHWA Highway Performance Monitoring System (HPMS) road sections with
//! annual average daily traffic (AADT), for the model's traffic-count check.
//!
//! FHWA publishes each state's full HPMS submittal for each data year as a
//! public ArcGIS feature service at `geo.dot.gov`, named
//! `Hosted/HPMS_FULL_<ST>_<year>`. The newest year is found by reading the
//! folder's service list (not hard-coded); a year is used only if its
//! service returns sections in the region's counties. Sections are read
//! with paged queries, one cached file per page, filtered on the server to
//! the region's counties (`county_id`).
//!
//! `county_id` is the county the State DOT reported. Connecticut's 2025
//! service still lists its eight former counties (1 to 15; read
//! 2026-11-15), not the nine planning regions that replaced them in 2022.
//! For such a state the sections of every former county that holds part of
//! the region are read (see [`crate::county_change`]), and a section is kept
//! when at least half its length lies inside the region's current counties.
//!
//! What the HPMS Field Manual (FHWA, December 2016, web edition, chapter 4)
//! says about the fields kept here, read 2026-11-15 at
//! <https://www.fhwa.dot.gov/policyinformation/hpms/fieldmanual/page05.cfm>:
//!
//! - Item 21 (AADT): bidirectional AADT on two-way facilities, directional
//!   AADT on one-way roadways and ramps. Growth factors are applied when the
//!   AADT is not from current-year counts. Counts on the NHS, Interstate, and
//!   principal arterials are taken at least every three years; minor
//!   arterials, major collectors, and urban minor collectors at least every
//!   six. AADT is required on all Federal-aid highways and ramps, so local
//!   roads (functional system 7) and rural minor collectors usually have
//!   none. The `Value_Text` and `Value_Date` fields are "available for State
//!   use": what a state puts there (Vermont uses `A` and `B`, and a January 1
//!   date) is not defined by FHWA, so this module keeps them as published.
//! - Item 3 (facility type): 1 one-way roadway, 2 two-way roadway, 4 ramp,
//!   5 non-mainline, 6 non-inventory direction (the second carriageway of a
//!   divided road, which carries no AADT of its own), 7 planned.
//! - Item 1 (functional system): 1 Interstate, 2 principal arterial (other
//!   freeways and expressways), 3 principal arterial (other), 4 minor
//!   arterial, 5 major collector, 6 minor collector, 7 local.

use serde::{Deserialize, Serialize};

use std::collections::BTreeSet;

use crate::county_change::CodeCrosswalk;
use crate::error::{DataError, MissingItem, Result};
use crate::fetch::Expect;
use crate::geo::{RegionShape, polyline_length_m};
use crate::provenance::{DatasetMeta, Severity};
use crate::region::{LonLat, Region, StateFips};
use crate::session::{DataSession, FileSpec};
use crate::tiger::TigerLayer;
use crate::vintage::YearChoice;

/// The ArcGIS server folder that holds the HPMS services.
pub const HPMS_FOLDER: &str = "https://geo.dot.gov/server/rest/services/Hosted";
/// Publisher shown in the ledger.
pub const HPMS_PUBLISHER: &str = "U.S. Department of Transportation, Federal Highway Administration (HPMS, from State DOT submittals)";
/// Rows per query page. The services allow 2,000; a smaller page keeps each
/// cached file small and stays under any lower server limit.
pub const HPMS_PAGE_SIZE: usize = 1000;

/// Fields read from each section.
const FIELDS: &str = "objectid,state_id,data_year,route_id,begin_point,end_point,f_system,\
facility_type,county_id,urban_id,through_lanes,aadt,aadt_vt,aadt_vd,aadt_single_unit,\
aadt_combination,section_length,route_number,route_name,nhs";

/// One HPMS section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HpmsSection {
    pub objectid: i64,
    pub data_year: Option<u16>,
    pub route_id: String,
    /// Milepoints along the route, miles.
    pub begin_point: f64,
    pub end_point: f64,
    /// Functional system, 1 to 7 (Item 1).
    pub f_system: Option<u8>,
    /// Facility type (Item 3): 1 one-way, 2 two-way, 4 ramp, 5 non-mainline,
    /// 6 non-inventory direction, 7 planned.
    pub facility_type: Option<u8>,
    /// Three-digit county FIPS code as a number.
    pub county_id: Option<u16>,
    /// Census urban area code, or a rural code.
    pub urban_id: Option<i64>,
    pub through_lanes: Option<i64>,
    /// Annual average daily traffic (Item 21): both directions on a two-way
    /// facility, one direction on a one-way roadway or ramp.
    pub aadt: Option<i64>,
    /// The state's `Value_Text` for AADT, as published (not defined by FHWA).
    pub aadt_value_text: Option<String>,
    /// The state's `Value_Date` for AADT, as published (not defined by FHWA).
    pub aadt_value_date: Option<String>,
    /// Single-unit truck and bus AADT (Item 22).
    pub aadt_single_unit: Option<i64>,
    /// Combination truck AADT (Item 24).
    pub aadt_combination: Option<i64>,
    /// Section length as reported, miles.
    pub section_length_mi: Option<f64>,
    pub route_number: Option<i64>,
    pub route_name: Option<String>,
    pub nhs: Option<i64>,
    /// Polyline parts in WGS84 longitude and latitude.
    pub paths: Vec<Vec<LonLat>>,
}

/// HPMS sections for the region's counties in one state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HpmsState {
    pub state: StateFips,
    pub data_year: u16,
    /// The feature service the sections came from.
    pub service_url: String,
    /// Sorted by `objectid`.
    pub sections: Vec<HpmsSection>,
}

impl HpmsState {
    /// Sections that carry an AADT on a facility type that has one of its
    /// own (one-way, two-way, ramp).
    pub fn counted(&self) -> impl Iterator<Item = &HpmsSection> {
        self.sections.iter().filter(|s| {
            s.aadt.is_some_and(|a| a > 0) && matches!(s.facility_type, Some(1) | Some(2) | Some(4))
        })
    }
}

/// HPMS for every state the region touches.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HpmsRegion {
    pub states: Vec<HpmsState>,
}

/// Percent-encodes the characters ArcGIS and Socrata query strings in this
/// crate use.
pub(crate) fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for c in s.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '\'' => out.push_str("%27"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '=' => out.push_str("%3D"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            ',' => out.push_str("%2C"),
            _ => out.push(c),
        }
    }
    out
}

/// Years for which the folder's service list has `HPMS_FULL_<ST>_<year>` as
/// a feature service, with the service name exactly as listed (the case
/// varies between years).
pub fn parse_hpms_services(json: &str, usps: &str) -> Result<Vec<(u16, String)>> {
    let v: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| DataError::parse("HPMS service list", e.to_string()))?;
    let services = v
        .get("services")
        .and_then(|s| s.as_array())
        .ok_or_else(|| DataError::parse("HPMS service list", "no services array"))?;
    let want = format!("hosted/hpms_full_{}_", usps.to_ascii_lowercase());
    let mut out: Vec<(u16, String)> = Vec::new();
    for s in services {
        let (Some(name), Some(kind)) = (
            s.get("name").and_then(|n| n.as_str()),
            s.get("type").and_then(|t| t.as_str()),
        ) else {
            continue;
        };
        if kind != "FeatureServer" {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix(&want) else {
            continue;
        };
        if rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_digit()) {
            let y: u16 = rest.parse().expect("four digits");
            let short = name.strip_prefix("Hosted/").unwrap_or(name).to_string();
            if !out.iter().any(|(yy, _)| *yy == y) {
                out.push((y, short));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Reads `{"count": n}` from a `returnCountOnly` query.
pub fn parse_count(json: &str, what: &str) -> Result<usize> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| DataError::parse(what, e.to_string()))?;
    if let Some(err) = v.get("error") {
        return Err(DataError::parse(
            what,
            format!("the service returned {err}"),
        ));
    }
    v.get("count")
        .and_then(|c| c.as_u64())
        .map(|c| c as usize)
        .ok_or_else(|| DataError::parse(what, "no count in the reply"))
}

fn int_of(v: &serde_json::Value) -> Option<i64> {
    match v {
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn float_of(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text_of(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Parses one page of an Esri JSON query reply. Returns the sections and the
/// `exceededTransferLimit` flag.
pub fn parse_hpms_page(json: &str, what: &str) -> Result<(Vec<HpmsSection>, bool)> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| DataError::parse(what, e.to_string()))?;
    if let Some(err) = v.get("error") {
        return Err(DataError::parse(
            what,
            format!("the service returned {err}"),
        ));
    }
    let feats = v
        .get("features")
        .and_then(|f| f.as_array())
        .ok_or_else(|| DataError::parse(what, "no features array"))?;
    let exceeded = v
        .get("exceededTransferLimit")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    let null = serde_json::Value::Null;
    let mut out = Vec::with_capacity(feats.len());
    for (i, f) in feats.iter().enumerate() {
        let a = f
            .get("attributes")
            .ok_or_else(|| DataError::parse(what, format!("feature {i} has no attributes")))?;
        let g = |k: &str| a.get(k).unwrap_or(&null);
        let objectid = int_of(g("objectid"))
            .ok_or_else(|| DataError::parse(what, format!("feature {i} has no objectid")))?;
        let mut paths = Vec::new();
        if let Some(ps) = f
            .get("geometry")
            .and_then(|g| g.get("paths"))
            .and_then(|p| p.as_array())
        {
            for p in ps {
                let mut pts = Vec::new();
                for xy in p.as_array().into_iter().flatten() {
                    let c = xy.as_array();
                    let (Some(lon), Some(lat)) = (
                        c.and_then(|c| c.first()).and_then(|x| x.as_f64()),
                        c.and_then(|c| c.get(1)).and_then(|y| y.as_f64()),
                    ) else {
                        return Err(DataError::parse(
                            what,
                            format!("section {objectid} has a malformed vertex"),
                        ));
                    };
                    pts.push(LonLat { lon, lat });
                }
                if pts.len() >= 2 {
                    paths.push(pts);
                }
            }
        }
        let small = |k: &str| int_of(g(k)).and_then(|x| u8::try_from(x).ok());
        out.push(HpmsSection {
            objectid,
            data_year: int_of(g("data_year")).and_then(|x| u16::try_from(x).ok()),
            route_id: text_of(g("route_id")).unwrap_or_default(),
            begin_point: float_of(g("begin_point")).unwrap_or(f64::NAN),
            end_point: float_of(g("end_point")).unwrap_or(f64::NAN),
            f_system: small("f_system"),
            facility_type: small("facility_type"),
            county_id: int_of(g("county_id")).and_then(|x| u16::try_from(x).ok()),
            urban_id: int_of(g("urban_id")),
            through_lanes: int_of(g("through_lanes")),
            aadt: int_of(g("aadt")),
            aadt_value_text: text_of(g("aadt_vt")),
            aadt_value_date: text_of(g("aadt_vd")),
            aadt_single_unit: int_of(g("aadt_single_unit")),
            aadt_combination: int_of(g("aadt_combination")),
            section_length_mi: float_of(g("section_length")),
            route_number: int_of(g("route_number")),
            route_name: text_of(g("route_name")),
            nhs: int_of(g("nhs")),
            paths,
        });
    }
    Ok((out, exceeded))
}

/// The county numbers HPMS uses for the region's counties in one state: the
/// county FIPS codes, or, where county codes changed after 2020, the codes
/// of every 2020 county that holds a block of one of the region's counties.
/// Sorted, each once.
pub fn hpms_counties(region: &Region, st: &StateFips, xw: &CodeCrosswalk) -> Vec<u16> {
    let number = |code: &str| code.parse::<u16>().expect("county FIPS is numeric");
    let set: BTreeSet<u16> = if xw.covers(st.code()) {
        region
            .counties_in(st)
            .iter()
            .flat_map(|c| xw.counties_2020(&c.geoid()))
            .map(|g| number(&g[2..]))
            .collect()
    } else {
        region
            .counties_in(st)
            .iter()
            .map(|c| number(c.county()))
            .collect()
    };
    set.into_iter().collect()
}

/// Whether at least half of a section's length lies inside the polygons.
/// `None` when the section has no line to measure.
pub fn mostly_inside(shape: &RegionShape, paths: &[Vec<LonLat>]) -> Option<bool> {
    // Sums in path order, so the answer does not depend on anything else.
    let total: f64 = paths.iter().map(|p| polyline_length_m(p)).sum();
    if total.is_nan() || total <= 0.0 {
        return None;
    }
    let inside: f64 = paths.iter().map(|p| shape.length_inside_m(p)).sum();
    Some(inside * 2.0 >= total)
}

/// Keeps the sections with at least half their length inside the polygons.
/// Returns them with the number left out for lying outside and the number
/// left out for having no line.
pub fn sections_inside(
    sections: Vec<HpmsSection>,
    shape: &RegionShape,
) -> (Vec<HpmsSection>, usize, usize) {
    let (mut outside, mut no_line) = (0, 0);
    let kept = sections
        .into_iter()
        .filter(|s| match mostly_inside(shape, &s.paths) {
            Some(true) => true,
            Some(false) => {
                outside += 1;
                false
            }
            None => {
                no_line += 1;
                false
            }
        })
        .collect();
    (kept, outside, no_line)
}

/// The `where` clause for the region's counties in one state.
fn county_where(counties: &[u16]) -> String {
    let list: Vec<String> = counties.iter().map(|c| c.to_string()).collect();
    format!("county_id IN ({})", list.join(","))
}

/// The count-only query URL for a service and county list.
fn count_url(service: &str, counties: &[u16]) -> String {
    format!(
        "{HPMS_FOLDER}/{service}/FeatureServer/0/query?where={}&returnCountOnly=true&f=json",
        enc(&county_where(counties))
    )
}

/// One page's query URL.
fn page_url(service: &str, counties: &[u16], offset: usize, n: usize) -> String {
    format!(
        "{HPMS_FOLDER}/{service}/FeatureServer/0/query?where={}&outFields={}&returnGeometry=true\
         &outSR=4326&geometryPrecision=6&orderByFields=objectid&resultOffset={offset}\
         &resultRecordCount={n}&f=json",
        enc(&county_where(counties)),
        enc(FIELDS)
    )
}

impl DataSession {
    /// HPMS sections in the region's counties, one entry per state, from the
    /// newest data year whose service has sections there (or the year the
    /// caller sets).
    pub fn hpms(&mut self, region: &Region, year: YearChoice) -> Result<HpmsRegion> {
        let list_url = format!("{HPMS_FOLDER}?f=json");
        let list = self.index_text(
            &list_url,
            "HPMS feature service list (geo.dot.gov)",
            Expect::Json,
        )?;
        let xw = self.code_crosswalk(region)?;
        let mut states = Vec::new();
        for st in region.states() {
            // Where county codes changed after 2020, HPMS lists the former
            // counties, which are not the region's: the sections are cut to
            // the region's current county boundaries below.
            let converted = xw.covers(st.code());
            let counties = hpms_counties(region, &st, &xw);
            let outline = if converted {
                let part = Region::new(
                    region.name.clone(),
                    region.counties_in(&st).into_iter().cloned(),
                )?;
                let b = self.tiger_boundaries(TigerLayer::County, &part, YearChoice::Latest)?;
                Some((RegionShape::from_boundaries(&b, 0.0)?, b.year))
            } else {
                None
            };
            let years = parse_hpms_services(&list.text, st.usps())?;
            if years.is_empty() {
                return Err(DataError::VintageNotFound {
                    what: format!("an HPMS_FULL service for {}", st.name()),
                    looked_in: list_url.clone(),
                });
            }
            let newest = years.last().expect("not empty").0;
            let candidates: Vec<(u16, String)> = match year {
                YearChoice::Latest => years.iter().rev().cloned().collect(),
                YearChoice::Year(y) => years.iter().filter(|(yy, _)| *yy == y).cloned().collect(),
            };
            let mut chosen = None;
            for (y, svc) in candidates {
                let url = count_url(&svc, &counties);
                let t = self.index_text(
                    &url,
                    &format!("HPMS section count for {} {y}", st.name()),
                    Expect::Json,
                )?;
                let n = parse_count(
                    &t.text,
                    &format!("HPMS section count for {} {y}", st.name()),
                )?;
                if n > 0 {
                    chosen = Some((y, svc, n, t.describe()));
                    break;
                }
            }
            let Some((y, svc, n, count_evidence)) = chosen else {
                return Err(DataError::VintageNotFound {
                    what: format!("HPMS sections in the region's {} counties", st.name()),
                    looked_in: list_url.clone(),
                });
            };
            let method = match year {
                YearChoice::Year(_) => format!("year {y} set by the caller (override)"),
                YearChoice::Latest => {
                    let mut m = format!(
                        "newest HPMS_FULL_{}_<year> service listed at {} that returns sections in the region's \
                         counties ({n} sections; {count_evidence})",
                        st.usps(),
                        list.describe()
                    );
                    if y != newest {
                        m.push_str(&format!(
                            "; the {newest} service returned no sections for these counties"
                        ));
                    }
                    m
                }
            };
            if y != newest && year == YearChoice::Latest {
                self.add_notice(
                    &format!("hpms-{}", st.usps_lower()),
                    Severity::Warning,
                    format!(
                        "HPMS for {} uses data year {y}: the {newest} service lists no sections in the region's counties.",
                        st.name()
                    ),
                );
            }
            let service_url = format!("{HPMS_FOLDER}/{svc}/FeatureServer");
            let pages = n.div_ceil(HPMS_PAGE_SIZE);
            let county_tag: Vec<String> = counties.iter().map(|c| format!("{c:03}")).collect();
            let specs: Vec<FileSpec> = (0..pages)
                .map(|p| {
                    let offset = p * HPMS_PAGE_SIZE;
                    let want = HPMS_PAGE_SIZE.min(n - offset);
                    let title = format!(
                        "HPMS road sections with AADT, {}, data year {y}, {} {} (page {} of {pages})",
                        st.name(),
                        if converted {
                            "2020 counties"
                        } else {
                            "counties"
                        },
                        county_tag.join(" "),
                        p + 1
                    );
                    FileSpec {
                        dataset_id: format!("hpms-{}", st.usps_lower()),
                        // The section count is part of the name: a page
                        // cached under one count is never reused after the
                        // service's count changes, which would otherwise
                        // leave a short page in the cache for good.
                        file_name: format!(
                            "hpms_{}_{y}_c{}_n{n}_p{}of{pages}.json",
                            st.usps_lower(),
                            county_tag.join("-"),
                            p + 1
                        ),
                        url: page_url(&svc, &counties, offset, want),
                        with_key: false,
                        expect: Expect::Json,
                        label: title.clone(),
                        meta: DatasetMeta {
                            title,
                            publisher: HPMS_PUBLISHER.into(),
                            license: "No terms stated: the feature service's copyright and license fields are \
                                      empty. HPMS data are reported to FHWA by each State DOT."
                                .into(),
                            attribution: format!(
                                "Federal Highway Administration, Highway Performance Monitoring System, {} data \
                                 year {y} (feature service {svc}, geo.dot.gov), accessed {{accessed}}.",
                                st.name()
                            ),
                            vintage: y.to_string(),
                            vintage_method: method.clone(),
                        },
                        checksum: None,
                    }
                })
                .collect();
            let files = self.ensure_files(&specs)?;
            let mut sections = Vec::with_capacity(n);
            for (p, f) in files.iter().enumerate() {
                let text =
                    std::fs::read_to_string(&f.path).map_err(|e| DataError::io(&f.path, &e))?;
                let what = f.path.display().to_string();
                let (mut secs, _) = parse_hpms_page(&text, &what)?;
                let want = HPMS_PAGE_SIZE.min(n - p * HPMS_PAGE_SIZE);
                if secs.len() != want {
                    return Err(DataError::parse(
                        what,
                        format!(
                            "page {} returned {} sections where {want} were expected; the service may \
                             have changed since the count was read",
                            p + 1,
                            secs.len()
                        ),
                    ));
                }
                sections.append(&mut secs);
            }
            sections.sort_by_key(|s| s.objectid);
            let before = sections.len();
            sections.dedup_by_key(|s| s.objectid);
            if sections.len() != before {
                return Err(DataError::parse(
                    service_url,
                    "the same section appeared on two pages; the service may have changed while it was read",
                ));
            }
            if let Some((shape, boundary_year)) = &outline {
                let (kept, outside, no_line) = sections_inside(sections, shape);
                sections = kept;
                self.add_notice(
                    &format!("hpms-{}", st.usps_lower()),
                    Severity::Info,
                    format!(
                        "HPMS for {} ({y}) lists road sections by the former counties. The app read the {before} \
                         sections of former counties {} and kept the {} with at least half their length inside \
                         the region's current counties ({boundary_year} TIGER/Line county boundaries). Left out: \
                         {outside} outside the region, and {no_line} with no line in the file, which cannot be \
                         placed.",
                        st.name(),
                        county_tag.join(", "),
                        sections.len()
                    ),
                );
            }
            self.add_notice(
                &format!("hpms-{}", st.usps_lower()),
                Severity::Info,
                format!(
                    "HPMS AADT for {} ({y}) is the state's estimate for the data year. On two-way roads it counts \
                     both directions; on one-way roads and ramps, one direction. Where no count was taken that \
                     year the state grows an older count (HPMS Field Manual, Item 21). Local roads carry no AADT.",
                    st.name()
                ),
            );
            states.push(HpmsState {
                state: st,
                data_year: y,
                service_url,
                sections,
            });
        }
        Ok(HpmsRegion { states })
    }
}

/// Collects every missing item from several offline errors, so a plan sees
/// all of them at once.
pub(crate) fn merge_missing(errs: Vec<DataError>) -> Result<()> {
    let mut items: Vec<MissingItem> = Vec::new();
    for e in errs {
        match e {
            DataError::MissingFromCache { items: mut i } => items.append(&mut i),
            other => return Err(other),
        }
    }
    if items.is_empty() {
        Ok(())
    } else {
        Err(DataError::MissingFromCache { items })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::NetworkMode;
    use crate::fetch::tests::{Script, ok};
    use crate::region::CountyFips;
    use crate::session::tests::{session, temp_dir};

    const LIST: &str = r#"{"services":[
        {"name":"Hosted/HPMS_Full_VT_2019","type":"FeatureServer"},
        {"name":"Hosted/HPMS_FULL_VT_2024","type":"FeatureServer"},
        {"name":"Hosted/HPMS_FULL_VT_2025","type":"FeatureServer"},
        {"name":"Hosted/HPMS_FULL_VT_2025","type":"VectorTileServer"},
        {"name":"Hosted/HPMS_FULL_VTX_2026","type":"FeatureServer"},
        {"name":"Hosted/HPMS_FULL_NH_2026","type":"FeatureServer"},
        {"name":"Hosted/HPMS_VT_GeoIntersections_2019","type":"FeatureServer"}]}"#;

    fn page(ids: &[i64]) -> String {
        let feats: Vec<String> = ids
            .iter()
            .map(|id| {
                format!(
                    r#"{{"attributes":{{"objectid":{id},"data_year":2025,"route_id":"US0007","begin_point":0.0,
                    "end_point":0.25,"f_system":3,"facility_type":2,"county_id":7,"aadt":12000,"aadt_vt":"A",
                    "aadt_vd":"2023-01-01","aadt_single_unit":300,"aadt_combination":null,"section_length":0.25}},
                    "geometry":{{"paths":[[[-73.2,44.4],[-73.2,44.4036]]]}}}}"#
                )
            })
            .collect();
        format!(
            r#"{{"features":[{}],"exceededTransferLimit":false}}"#,
            feats.join(",")
        )
    }

    #[test]
    fn service_list_years_and_names() {
        let y = parse_hpms_services(LIST, "VT").unwrap();
        assert_eq!(
            y,
            vec![
                (2019, "HPMS_Full_VT_2019".to_string()),
                (2024, "HPMS_FULL_VT_2024".to_string()),
                (2025, "HPMS_FULL_VT_2025".to_string())
            ]
        );
        assert!(parse_hpms_services(LIST, "CA").unwrap().is_empty());
        assert!(parse_hpms_services("{}", "VT").is_err());
    }

    #[test]
    fn page_parsing() {
        let (s, more) = parse_hpms_page(&page(&[5, 3]), "p").unwrap();
        assert!(!more);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].objectid, 5);
        assert_eq!(s[0].aadt, Some(12000));
        assert_eq!(s[0].aadt_combination, None);
        assert_eq!(s[0].aadt_value_date.as_deref(), Some("2023-01-01"));
        assert_eq!(s[0].paths[0].len(), 2);
        assert_eq!(s[0].facility_type, Some(2));
        let err = parse_hpms_page(r#"{"error":{"code":400}}"#, "p").unwrap_err();
        assert!(err.to_string().contains("the service returned"), "{err}");
        assert_eq!(parse_count(r#"{"count":2001}"#, "c").unwrap(), 2001);
        assert!(parse_count(r#"{"error":{"code":500}}"#, "c").is_err());
    }

    #[test]
    fn newest_year_with_sections_then_pages() {
        let root = temp_dir("hpms");
        let region = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        // List; 2025 count is zero; 2024 count is 1,001 (two pages).
        let ids1: Vec<i64> = (1..=1000).collect();
        let script = Script::new(vec![
            ok(200, vec![], LIST.as_bytes()),
            ok(200, vec![], br#"{"count":0}"#),
            ok(200, vec![], br#"{"count":1001}"#),
            ok(200, vec![], page(&ids1).as_bytes()),
            ok(200, vec![], page(&[1001]).as_bytes()),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let r = s.hpms(&region, YearChoice::Latest).unwrap();
        assert_eq!(r.states.len(), 1);
        assert_eq!(r.states[0].data_year, 2024);
        assert_eq!(r.states[0].sections.len(), 1001);
        assert_eq!(r.states[0].counted().count(), 1001);
        let reqs = script.requests();
        assert!(reqs[1].url.contains("HPMS_FULL_VT_2025"), "{}", reqs[1].url);
        assert!(
            reqs[1].url.contains("county_id%20IN%20%287%29"),
            "{}",
            reqs[1].url
        );
        assert!(
            reqs[4]
                .url
                .contains("resultOffset=1000&resultRecordCount=1")
        );
        assert!(
            s.ledger()
                .notices
                .iter()
                .any(|n| n.message.contains("uses data year 2024"))
        );
        assert_eq!(s.ledger().records.len(), 2);
        // Offline, everything comes from the cache.
        let mut off = session(&Script::new(vec![]), &root, NetworkMode::Offline);
        let again = off.hpms(&region, YearChoice::Latest).unwrap();
        assert_eq!(again, r);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn short_page_is_an_error() {
        let root = temp_dir("hpms-short");
        let region = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        let script = Script::new(vec![
            ok(200, vec![], LIST.as_bytes()),
            ok(200, vec![], br#"{"count":3}"#),
            ok(200, vec![], page(&[1, 2]).as_bytes()),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let e = s.hpms(&region, YearChoice::Latest).unwrap_err().to_string();
        assert!(
            e.contains("returned 2 sections where 3 were expected"),
            "{e}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The same section on two pages means the service changed while it was
    /// read: an error, never a silent duplicate.
    #[test]
    fn duplicated_section_is_an_error() {
        let root = temp_dir("hpms-dup");
        let region = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        let ids1: Vec<i64> = (1..=1000).collect();
        let script = Script::new(vec![
            ok(200, vec![], LIST.as_bytes()),
            ok(200, vec![], br#"{"count":1001}"#),
            ok(200, vec![], page(&ids1).as_bytes()),
            // Page 2 repeats section 1000.
            ok(200, vec![], page(&[1000]).as_bytes()),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let e = s.hpms(&region, YearChoice::Latest).unwrap_err().to_string();
        assert!(e.contains("the same section appeared on two pages"), "{e}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Review finding 12: pages cached under one section count are not
    /// reused when the service's count changes within the same page count.
    #[test]
    fn a_changed_count_reads_fresh_pages() {
        let root = temp_dir("hpms-recount");
        let region = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        let first = Script::new(vec![
            ok(200, vec![], LIST.as_bytes()),
            ok(200, vec![], br#"{"count":2}"#),
            ok(200, vec![], page(&[1, 2]).as_bytes()),
        ]);
        let mut s = session(&first, &root, NetworkMode::Online);
        assert_eq!(
            s.hpms(&region, YearChoice::Year(2025)).unwrap().states[0]
                .sections
                .len(),
            2
        );
        assert!(first.requests()[2].url.contains("resultRecordCount=2"));
        // Later the service has three sections, still one page. Once the
        // cached listings have aged out (removed here), the count is read
        // again, and the page must be fetched again, not taken from the
        // file cached under the old count.
        std::fs::remove_dir_all(root.join("_index")).unwrap();
        let later = Script::new(vec![
            ok(200, vec![], LIST.as_bytes()),
            ok(200, vec![], br#"{"count":3}"#),
            ok(200, vec![], page(&[1, 2, 3]).as_bytes()),
        ]);
        let mut s = session(&later, &root, NetworkMode::Online);
        let r = s.hpms(&region, YearChoice::Year(2025)).unwrap();
        assert_eq!(r.states[0].sections.len(), 3);
        assert_eq!(later.requests().len(), 3);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn encoding() {
        assert_eq!(enc("a = 'b' (c)"), "a%20%3D%20%27b%27%20%28c%29");
    }

    fn ll(lon: f64, lat: f64) -> LonLat {
        LonLat { lon, lat }
    }

    /// A square region: longitude -72.0 to -71.9, latitude 41.0 to 41.1.
    fn square() -> RegionShape {
        RegionShape::new(
            &[vec![
                ll(-72.0, 41.0),
                ll(-71.9, 41.0),
                ll(-71.9, 41.1),
                ll(-72.0, 41.1),
                ll(-72.0, 41.0),
            ]],
            0.0,
        )
        .unwrap()
    }

    #[test]
    fn a_changed_state_is_asked_for_its_former_counties() {
        let xw = crate::county_change::tests::sample();
        let (ct, vt) = (StateFips::new("09").unwrap(), StateFips::new("50").unwrap());
        let region = |list: &[(&str, &str)]| {
            Region::new(
                "t",
                list.iter().map(|(s, c)| CountyFips::new(s, c).unwrap()),
            )
            .unwrap()
        };
        // Planning region 09150 holds blocks of former counties 09013 and
        // 09015; Vermont's county is asked for by its own number.
        let r = region(&[("09", "150"), ("50", "007")]);
        assert_eq!(hpms_counties(&r, &ct, &xw), [13, 15]);
        assert_eq!(hpms_counties(&r, &vt, &xw), [7]);
        assert_eq!(
            county_where(&hpms_counties(&r, &ct, &xw)),
            "county_id IN (13,15)"
        );
        // Two planning regions that share a former county ask for it once.
        let two = region(&[("09", "150"), ("09", "180")]);
        assert_eq!(hpms_counties(&two, &ct, &xw), [11, 13, 15]);
        // Without the crosswalk the planning region's own number is asked
        // for, which HPMS does not list: the reviewers' "HPMS finds nothing".
        assert_eq!(hpms_counties(&r, &ct, &CodeCrosswalk::none()), [150]);
    }

    #[test]
    fn a_section_is_kept_when_at_least_half_its_length_is_inside() {
        let shape = square();
        let line = |a: (f64, f64), b: (f64, f64)| vec![vec![ll(a.0, a.1), ll(b.0, b.1)]];
        // Inside, and outside.
        assert_eq!(
            mostly_inside(&shape, &line((-71.98, 41.05), (-71.92, 41.05))),
            Some(true)
        );
        assert_eq!(
            mostly_inside(&shape, &line((-72.30, 41.05), (-72.20, 41.05))),
            Some(false)
        );
        // Across the west edge at -72.0: three quarters inside is kept, one
        // quarter inside is not.
        assert_eq!(
            mostly_inside(&shape, &line((-72.01, 41.05), (-71.97, 41.05))),
            Some(true)
        );
        assert_eq!(
            mostly_inside(&shape, &line((-72.03, 41.05), (-71.99, 41.05))),
            Some(false)
        );
        // Two parts are measured together: a short part outside does not
        // remove a long part inside.
        let mut parts = line((-71.98, 41.05), (-71.92, 41.05));
        parts.extend(line((-72.21, 41.05), (-72.20, 41.05)));
        assert_eq!(mostly_inside(&shape, &parts), Some(true));
        // No line, or a line with no length, cannot be placed.
        assert_eq!(mostly_inside(&shape, &[]), None);
        assert_eq!(
            mostly_inside(&shape, &line((-71.95, 41.05), (-71.95, 41.05))),
            None
        );
    }

    /// One section with the given ID, county, and line.
    fn section_json(id: i64, county: u16, path: &str) -> String {
        format!(
            r#"{{"attributes":{{"objectid":{id},"data_year":2025,"route_id":"R","begin_point":0.0,
            "end_point":1.0,"f_system":3,"facility_type":2,"county_id":{county},"aadt":5000}}{path}}}"#
        )
    }

    /// Four sections of former counties 13 and 15: inside the square,
    /// outside it, three quarters inside, and one with no line.
    fn ct_page() -> String {
        let geom =
            |a: f64, b: f64| format!(r#","geometry":{{"paths":[[[{a},41.05],[{b},41.05]]]}}"#);
        format!(
            r#"{{"features":[{},{},{},{}],"exceededTransferLimit":false}}"#,
            section_json(1, 15, &geom(-71.98, -71.92)),
            section_json(2, 15, &geom(-72.30, -72.20)),
            section_json(3, 13, &geom(-72.01, -71.97)),
            section_json(4, 13, "")
        )
    }

    #[test]
    fn sections_outside_the_region_are_left_out_and_counted() {
        let (secs, _) = parse_hpms_page(&ct_page(), "p").unwrap();
        let (kept, outside, no_line) = sections_inside(secs, &square());
        let ids: Vec<i64> = kept.iter().map(|s| s.objectid).collect();
        assert_eq!(ids, [1, 3]);
        assert_eq!((outside, no_line), (1, 1));
    }

    /// The whole path for a region in a state whose county codes changed:
    /// the former counties are asked for, and the sections are cut to the
    /// region's current county boundary.
    #[test]
    fn a_changed_state_reads_former_counties_and_keeps_sections_in_the_region() {
        use std::io::Write;
        let root = temp_dir("hpms-ct");
        let region = Region::new("t", [CountyFips::new("09", "150").unwrap()]).unwrap();
        // The LODES block crosswalk: 09150 holds blocks of 09013 and 09015.
        let xwalk = b"tabblk2020,st,cty\n090159001001000,09,09150\n090139002001000,09,09150\n\
                      090159003001000,09,09180\n";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(xwalk).unwrap();
        let gz = gz.finish().unwrap();
        let sum = format!("{}  ct_xwalk.csv\n", crate::sha256::sha256_hex(xwalk));
        // The national county file: 09150 is the square, 09180 lies west of it.
        let zdir = root.join("make-zip");
        let county_zip = std::fs::read(crate::tiger::tests::square_zip(
            &zdir,
            "tl_2099_us_county",
            &[
                ("09150", 1, 0, 41.0, -72.0, 0.1),
                ("09180", 1, 0, 41.0, -72.4, 0.3),
            ],
        ))
        .unwrap();
        std::fs::remove_dir_all(&zdir).unwrap();
        let script = Script::new(vec![
            ok(
                200,
                vec![],
                br#"{"services":[{"name":"Hosted/HPMS_FULL_CT_2025","type":"FeatureServer"}]}"#,
            ),
            ok(
                200,
                vec![],
                b"Data Vintage: 20261014_0725\nRelease Format Version 8.5\n",
            ),
            ok(200, vec![], &gz),
            ok(200, vec![], sum.as_bytes()),
            ok(200, vec![], br#"<a href="TIGER2099/">TIGER2099/</a>"#),
            ok(
                200,
                vec![],
                br#"<a href="tl_2099_us_county.zip">tl_2099_us_county.zip</a>"#,
            ),
            ok(200, vec![], &county_zip),
            ok(200, vec![], br#"{"count":4}"#),
            ok(200, vec![], ct_page().as_bytes()),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let r = s.hpms(&region, YearChoice::Latest).unwrap();
        let reqs = script.requests();
        // The count and the page ask for the former counties, not 150.
        for i in [7, 8] {
            assert!(
                reqs[i].url.contains("county_id%20IN%20%2813%2C15%29"),
                "{}",
                reqs[i].url
            );
        }
        let ids: Vec<i64> = r.states[0].sections.iter().map(|x| x.objectid).collect();
        assert_eq!(ids, [1, 3]);
        let notes: Vec<&str> = s
            .ledger()
            .notices
            .iter()
            .map(|n| n.message.as_str())
            .collect();
        assert!(
            notes.iter().any(|n| n.contains(
                "The app read the 4 sections of former counties 013, 015 and kept the 2 with at least half \
                 their length inside the region's current counties (2099 TIGER/Line county boundaries). Left \
                 out: 1 outside the region, and 1 with no line in the file, which cannot be placed."
            )),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.starts_with("Connecticut's sources use two sets of county codes.")),
            "{notes:?}"
        );
        // Offline, the same sections come from the cache.
        let mut off = session(&Script::new(vec![]), &root, NetworkMode::Offline);
        assert_eq!(off.hpms(&region, YearChoice::Latest).unwrap(), r);
        std::fs::remove_dir_all(&root).ok();
    }
}

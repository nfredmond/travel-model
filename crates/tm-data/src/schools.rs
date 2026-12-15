//! Schools and colleges from the National Center for Education Statistics
//! (NCES), U.S. Department of Education:
//!
//! - **Public schools.** Locations from the EDGE public school geocodes
//!   (`EDGE_GEOCODE_PUBLICSCH_yyzz.zip`) and enrollment by grade from the
//!   Common Core of Data (CCD) school membership file, joined on the 12-digit
//!   NCES school ID. The membership file is about 210 MB zipped (2.3 GB of
//!   CSV) and packed with Deflate64, read by [`crate::deflate64`]. Its grade
//!   totals are cached as a small national extract, so later regions reuse
//!   them without reading the big file again.
//! - **Private schools.** The Private School Survey (PSS) public-use file,
//!   which carries coordinates and enrollment by grade. NCES puts this file
//!   behind a data usage agreement (statistical use only), so the caller must
//!   pass [`SchoolOptions::accept_nces_data_usage_agreement`].
//! - **Colleges.** IPEDS institutional characteristics (`HDyyyy`) for
//!   location, fall enrollment (`EFyyyyA`) for full-time and part-time
//!   headcounts, and distance education (`EFyyyyA_DIST`) to leave out students
//!   enrolled only in online courses.
//!
//! Years are discovered from the publisher: the CCD file catalog API, the
//! EDGE and PSS download pages, and, for IPEDS (whose download page needs a
//! browser session), by probing file names one year at a time with a
//! one-byte range request, the result cached for a day.
//!
//! Formats confirmed against the live files on 2026-11-15.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, Cursor, Read};

use serde::{Deserialize, Serialize};
use shapefile::dbase::{self, FieldValue};

use crate::cache::{NetworkMode, write_atomic};
use crate::deflate64::open_zip_member;
use crate::error::{DataError, MissingItem, Result};
use crate::fetch::Expect;
use crate::provenance::{DatasetMeta, ExtractSource, Severity};
use crate::region::{LonLat, Region};
use crate::session::{DataSession, FileSpec};
use crate::utc;
use crate::vintage::YearChoice;

/// Publisher name for every NCES source.
pub const NCES_PUBLISHER: &str =
    "National Center for Education Statistics (NCES), U.S. Department of Education";

/// Terms for CCD and EDGE files.
pub const NCES_TERMS: &str = "A work of the U.S. Government, not subject to copyright in the United States \
     (17 U.S.C. 105). The CCD and EDGE download pages state no license (checked 2026-11-15).";

/// Terms for IPEDS files. The complete data files page needs a browser
/// session, so its own terms stay unverified and the placeholder stays
/// visible in every IPEDS provenance record.
pub const IPEDS_TERMS: &str = "A work of the U.S. Government, not subject to copyright in the United States \
     (17 U.S.C. 105). The NCES help page (nces.ed.gov/help, read 2026-11-15) says information on the IES website at \
     ies.ed.gov is in the public domain and may be used without permission; it names ies.ed.gov, not nces.ed.gov. \
     [VERIFY: terms shown on the IPEDS complete data files page and NCES citation guidance for IPEDS]";

/// The NCES Data Usage Agreement shown before a Private School Survey
/// download (read at [`NCES_DATA_USAGE_AGREEMENT_URL`] on 2026-11-15). A
/// summary of its three requirements; the page has the full text, which a
/// program must show the user before setting
/// [`SchoolOptions::accept_nces_data_usage_agreement`].
pub const NCES_DATA_USAGE_AGREEMENT: &str = "NCES Data Usage Agreement: public use data collected and distributed \
     by NCES may be used only for statistical purposes. Users shall use the data for statistical purposes only, \
     make no use of the identity of any person or institution discovered inadvertently and advise NCES of any such \
     discovery, and not link any dataset with individually identifiable data from other NCES or non-NCES datasets.";

/// Where NCES publishes the full agreement.
pub const NCES_DATA_USAGE_AGREEMENT_URL: &str =
    "https://nces.ed.gov/ncesglobal/data_usage_agreement.asp";

const EDGE_PAGE: &str = "https://nces.ed.gov/programs/edge/Geographic/SchoolLocations";
const EDGE_DATA: &str = "https://nces.ed.gov/programs/edge/data/";
const CCD_LOOKUP: &str = "https://nces.ed.gov/ccd/datatables/api/Lookup/";
const CCD_FILES: &str = "https://nces.ed.gov/ccd/datatables/api/File/2/7/";
const PSS_PAGE: &str = "https://nces.ed.gov/surveys/pss/pssdata.asp";
const PSS_ZIP: &str = "https://nces.ed.gov/surveys/pss/zip/";
const IPEDS_FILES: &str = "https://nces.ed.gov/ipeds/complete-data-files/";

/// How many school years back to look for a release.
const LOOKBACK_YEARS: u16 = 5;

/// Options for school and college requests.
#[derive(Clone, Copy, Debug, Default)]
pub struct SchoolOptions {
    /// Fall year of the school year (2024 for 2024-25), or the newest.
    pub year: YearChoice,
    /// The caller has shown the user [`NCES_DATA_USAGE_AGREEMENT`] and the
    /// user agreed. Required for the Private School Survey.
    pub accept_nces_data_usage_agreement: bool,
}

/// A school with its enrollment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct School {
    /// NCES school ID (public, 12 digits) or PSS PPIN (private).
    pub id: String,
    pub name: String,
    /// Five-digit county GEOID of the school's location.
    pub county_geoid: String,
    pub location: LonLat,
    /// Students in grades 9 to 12 that the source reports (0 for a school
    /// without those grades); `None` when the source has no enrollment record
    /// for the school at all.
    pub grades_9_12: Option<i64>,
    /// True when the source lists grade 9 to 12 enrollment for the school
    /// but leaves one or more of those counts blank (not reported or
    /// suppressed), so `grades_9_12` is a lower bound.
    pub grades_9_12_incomplete: bool,
    /// All students the source counts at the school.
    pub total: Option<i64>,
    /// City of the school's location as the source gives it (empty when
    /// the source has none).
    #[serde(default)]
    pub city: String,
    /// Public schools: the `VIRTUAL` code in the CCD school characteristics
    /// file (`FULLVIRTUAL` exclusively virtual, `FACEVIRTUAL` primarily
    /// virtual, `SUPPVIRTUAL` supplemental, `NOTVIRTUAL` none, `MISSING`,
    /// `Not reported`). `None` for a private school, a school with no row
    /// in that file, or when the file is not published.
    #[serde(default)]
    pub virtual_status: Option<String>,
}

/// The CCD code for a school that teaches only online.
pub const CCD_FULLY_VIRTUAL: &str = "FULLVIRTUAL";
/// The CCD code for a school that teaches mainly online.
pub const CCD_PRIMARILY_VIRTUAL: &str = "FACEVIRTUAL";

impl School {
    /// True when the CCD classes the school as exclusively virtual: its
    /// students do not travel to the address the school is listed at.
    pub fn is_fully_virtual(&self) -> bool {
        self.virtual_status.as_deref() == Some(CCD_FULLY_VIRTUAL)
    }
    /// True when the CCD classes the school as primarily virtual.
    pub fn is_primarily_virtual(&self) -> bool {
        self.virtual_status.as_deref() == Some(CCD_PRIMARILY_VIRTUAL)
    }
}

/// Public schools in a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublicSchools {
    /// School year of the enrollment, for example `2024-25`.
    pub membership_year: String,
    /// School year of the locations.
    pub geocode_year: String,
    /// Sorted by ID.
    pub schools: Vec<School>,
    /// Schools located in the region with no row in the membership file.
    pub without_membership: usize,
    /// The CCD school characteristics release the virtual-school codes came
    /// from, for example `2024-25 (v.2a)`. `None` when the CCD catalog lists
    /// no such file for the membership year or the file has no `VIRTUAL`
    /// column, in which case no school carries a code.
    #[serde(default)]
    pub characteristics: Option<String>,
}

/// How much of the private school universe the PSS public-use file holds
/// for an area. The file lists only schools that answered the survey; each
/// carries a final weight (`PFNLWT`) that stands for itself and for similar
/// schools that did not answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PssResponse {
    /// The area counted, for example `Vermont` or `the United States`.
    pub area: String,
    /// Schools in the file.
    pub schools_in_file: usize,
    /// Sum of the final weights: NCES's estimate of the number of schools.
    pub schools_estimated: f64,
    /// Grades 9 to 12 students at the schools in the file.
    pub grades_9_12_in_file: i64,
    /// Grades 9 to 12 students times the final weight: NCES's estimate.
    pub grades_9_12_estimated: f64,
}

/// Private schools in a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrivateSchools {
    /// Survey year, for example `2023-24`.
    pub survey_year: String,
    pub schools: Vec<School>,
    /// Response for the region's states together, then for the whole file.
    /// Empty when the file has no weight column.
    #[serde(default)]
    pub response: Vec<PssResponse>,
}

/// A college with fall enrollment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct College {
    pub unitid: String,
    pub name: String,
    /// The one street address IPEDS lists for the institution (`ADDR`,
    /// `CITY`, `STABBR`, `ZIP`), for example `85 South Prospect Street,
    /// Burlington, VT 05405`. IPEDS reports one address and one enrollment
    /// count per institution, however many campuses it has.
    #[serde(default)]
    pub address: String,
    pub county_geoid: String,
    /// `None` when IPEDS gives no coordinates.
    pub location: Option<LonLat>,
    /// IPEDS sector code (1 public 4-year ... 9 private for-profit less than 2-year).
    pub sector: i64,
    pub full_time: i64,
    pub part_time: i64,
    /// Students enrolled only in distance education courses.
    pub exclusively_distance: i64,
}

impl College {
    /// Share of students who take at least one course in person.
    pub fn in_person_share(&self) -> f64 {
        let total = self.full_time + self.part_time;
        if total <= 0 {
            return 0.0;
        }
        (total - self.exclusively_distance.min(total)).max(0) as f64 / total as f64
    }
}

/// Colleges in a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Colleges {
    /// Fall of the enrollment count, for example 2024.
    pub fall_year: u16,
    /// `final` when the files carry NCES's revised (`_rv`) data, else `provisional`.
    pub release: String,
    /// Sorted by UNITID.
    pub colleges: Vec<College>,
}

fn parse_err(file: &str, msg: impl Into<String>) -> DataError {
    DataError::parse(file, msg)
}

/// `2024` to `2024-25`.
pub fn school_year_label(fall: u16) -> String {
    format!("{fall}-{:02}", (fall + 1) % 100)
}

/// `2024` to `2425`, the code NCES file names use.
pub fn school_year_code(fall: u16) -> String {
    format!("{:02}{:02}", fall % 100, (fall + 1) % 100)
}

/// Removes `<!-- ... -->` comments, which on the EDGE page hide links to
/// files not yet released.
pub fn strip_html_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        match rest[i..].find("-->") {
            Some(j) => rest = &rest[i + j + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Fall years whose file `<prefix><yyzz><suffix>` the page links to outside
/// comments (four-digit school-year codes such as `2425`).
pub fn linked_school_years(html: &str, prefix: &str, suffix: &str) -> BTreeSet<u16> {
    let text = strip_html_comments(html);
    let mut years = BTreeSet::new();
    let mut from = 0;
    while let Some(i) = text[from..].find(prefix) {
        let start = from + i + prefix.len();
        from = start;
        // `get` returns None when the page ends within four bytes or the
        // fourth byte falls inside a multibyte character: no year there.
        let (Some(code), Some(rest)) = (text.get(start..start + 4), text.get(start + 4..)) else {
            continue;
        };
        if code.bytes().all(|b| b.is_ascii_digit()) && rest.starts_with(suffix) {
            let a: u16 = code[..2].parse().unwrap_or(0);
            let b: u16 = code[2..].parse().unwrap_or(0);
            if (a + 1) % 100 == b {
                // Two-digit years: 00 to 79 are 2000s, 80 to 99 are 1900s.
                years.insert(if a < 80 { 2000 + a } else { 1900 + a });
            }
        }
    }
    years
}

/// CCD school years from the catalog API: (API id, fall year), newest first.
pub fn parse_ccd_years(json: &str) -> Result<Vec<(u32, u16)>> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| parse_err("CCD year list", e.to_string()))?;
    let list = v["schoolYears"]
        .as_array()
        .ok_or_else(|| parse_err("CCD year list", "no schoolYears array"))?;
    let mut out: Vec<(u32, u16)> = list
        .iter()
        .filter_map(|y| {
            let id = y["id"].as_u64()? as u32;
            let fall: u16 = y["schoolYearShort"].as_str()?.parse().ok()?;
            (id > 0).then_some((id, fall))
        })
        .collect();
    out.sort_by_key(|y| std::cmp::Reverse(y.1));
    Ok(out)
}

/// The school membership data file URL and version in one year's CCD catalog.
pub fn find_ccd_membership(json: &str) -> Result<Option<(String, String)>> {
    find_ccd_school_file(json, "Membership")
}

/// The CCD catalog's name for the school file that carries the `VIRTUAL` code.
pub const CCD_CHARACTERISTICS_COMPONENT: &str = "School Characteristics";

/// The school-level data file (URL and version) of one component, for
/// example `Membership` or `School Characteristics`, in one year's CCD
/// catalog. Component names are compared after trimming, because the
/// catalog pads some of them with a space.
pub fn find_ccd_school_file(json: &str, component: &str) -> Result<Option<(String, String)>> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| parse_err("CCD file list", e.to_string()))?;
    let mut found = Vec::new();
    fn walk(v: &serde_json::Value, component: &str, found: &mut Vec<(String, String)>) {
        match v {
            serde_json::Value::Object(m) => {
                if let Some(url) = m.get("fileURL").and_then(|u| u.as_str()) {
                    let is = |k: &str, want: &str| {
                        m.get(k).and_then(|x| x.as_str()).map(str::trim) == Some(want)
                    };
                    if is("component", component)
                        && is("elementType", "Data File")
                        && is("level", "School")
                        && url.ends_with(".zip")
                    {
                        let ver = m
                            .get("version")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        found.push((url.to_string(), ver));
                    }
                    return;
                }
                for x in m.values() {
                    walk(x, component, found);
                }
            }
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, component, found)),
            _ => {}
        }
    }
    walk(&v, component, &mut found);
    found.sort();
    found.dedup();
    if found.len() > 1 {
        return Err(parse_err(
            "CCD file list",
            format!("more than one school {component} file: {found:?}"),
        ));
    }
    Ok(found.pop())
}

/// Reads the CCD school characteristics CSV: NCES school ID to its
/// `VIRTUAL` code, trimmed (`FULLVIRTUAL`, `FACEVIRTUAL`, `SUPPVIRTUAL`,
/// `NOTVIRTUAL`, `MISSING`, `Not reported`). `Ok(None)` when the file has
/// no `VIRTUAL` column, as files before the code was collected do not.
pub fn read_ccd_characteristics<R: Read>(r: R) -> Result<Option<BTreeMap<String, String>>> {
    let file = "CCD school characteristics file";
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(BufReader::with_capacity(1 << 20, r));
    let h = rdr
        .byte_headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let col = |name: &str| h.iter().position(|c| c == name.as_bytes());
    let c_id = col("NCESSCH").ok_or_else(|| parse_err(file, "no NCESSCH column"))?;
    let Some(c_virtual) = col("VIRTUAL") else {
        return Ok(None);
    };
    let mut out = BTreeMap::new();
    let mut rec = csv::ByteRecord::new();
    while rdr
        .read_byte_record(&mut rec)
        .map_err(|e| parse_err(file, e.to_string()))?
    {
        let id = String::from_utf8_lossy(&rec[c_id]).trim().to_string();
        let code = String::from_utf8_lossy(&rec[c_virtual]).trim().to_string();
        if !id.is_empty() {
            out.insert(id, code);
        }
    }
    Ok(Some(out))
}

/// Grade 9 to 12 counts and the school total for one public school.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GradeCounts {
    /// Sum of the reported grade 9 to 12 counts (0 when there are none).
    pub g9_12: i64,
    /// Grade 9 to 12 rows whose count is blank (not reported or suppressed).
    pub g9_12_blank: u32,
    pub total: Option<i64>,
}

/// Reads the CCD membership CSV (long format) and keeps, per school, the
/// sum of the `Subtotal 4 - By Grade` rows for grades 9 to 12, the number of
/// those rows with a blank count (not reported or suppressed), and the
/// `Education Unit Total`. A school appears if it has either kind of row.
pub fn read_ccd_membership<R: Read>(r: R) -> Result<BTreeMap<String, GradeCounts>> {
    let file = "CCD school membership file";
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(BufReader::with_capacity(1 << 20, r));
    let h = rdr
        .byte_headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let col = |name: &str| {
        h.iter()
            .position(|c| c == name.as_bytes())
            .ok_or_else(|| parse_err(file, format!("no {name} column")))
    };
    let (c_id, c_grade, c_count, c_ind) = (
        col("NCESSCH")?,
        col("GRADE")?,
        col("STUDENT_COUNT")?,
        col("TOTAL_INDICATOR")?,
    );
    let grades: [&[u8]; 4] = [b"Grade 9", b"Grade 10", b"Grade 11", b"Grade 12"];
    let mut out: BTreeMap<String, GradeCounts> = BTreeMap::new();
    let mut rec = csv::ByteRecord::new();
    let mut line = 1u64;
    while rdr
        .read_byte_record(&mut rec)
        .map_err(|e| parse_err(file, e.to_string()))?
    {
        line += 1;
        let ind = &rec[c_ind];
        let is_grade = ind == b"Subtotal 4 - By Grade";
        let is_total = ind == b"Education Unit Total";
        if !is_grade && !is_total {
            continue;
        }
        if is_grade && !grades.contains(&&rec[c_grade]) {
            continue;
        }
        let id = String::from_utf8_lossy(&rec[c_id]).trim().to_string();
        let raw = std::str::from_utf8(&rec[c_count]).unwrap_or("").trim();
        let e = out.entry(id).or_default();
        if raw.is_empty() {
            if is_grade {
                e.g9_12_blank += 1;
            }
            continue;
        }
        let n: i64 = raw.parse().map_err(|_| {
            parse_err(
                file,
                format!("line {line}: STUDENT_COUNT {raw:?} is not a whole number"),
            )
        })?;
        if is_grade {
            e.g9_12 += n;
        } else {
            e.total = Some(e.total.unwrap_or(0) + n);
        }
    }
    Ok(out)
}

const EXTRACT_HEADER: &str = "NCESSCH,G9_12,G9_12_BLANK,TOTAL";

/// The national extract kept in the cache: `NCESSCH,G9_12,G9_12_BLANK,TOTAL`.
pub fn write_grade_extract(m: &BTreeMap<String, GradeCounts>) -> String {
    let mut s = format!("{EXTRACT_HEADER}\n");
    for (id, g) in m {
        let total = g.total.map(|x| x.to_string()).unwrap_or_default();
        s.push_str(&format!("{id},{},{},{total}\n", g.g9_12, g.g9_12_blank));
    }
    s
}

pub fn read_grade_extract(text: &str) -> Result<BTreeMap<String, GradeCounts>> {
    let file = "CCD grade extract";
    let mut lines = text.lines();
    if lines.next() != Some(EXTRACT_HEADER) {
        return Err(parse_err(file, "unexpected header"));
    }
    let mut out = BTreeMap::new();
    for l in lines.filter(|l| !l.is_empty()) {
        let f: Vec<&str> = l.split(',').collect();
        let bad = || parse_err(file, format!("bad line {l:?}"));
        if f.len() != 4 {
            return Err(bad());
        }
        out.insert(
            f[0].to_string(),
            GradeCounts {
                g9_12: f[1].parse().map_err(|_| bad())?,
                g9_12_blank: f[2].parse().map_err(|_| bad())?,
                total: f[3].trim().parse().ok(),
            },
        );
    }
    Ok(out)
}

/// A located public school from the EDGE geocode file.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeSchool {
    pub id: String,
    pub name: String,
    pub county_geoid: String,
    pub location: LonLat,
    pub school_year: String,
    /// `CITY` of the school's location (empty when the file has no such field).
    pub city: String,
}

fn dbf_text(rec: &dbase::Record, name: &str) -> String {
    match rec.get(name) {
        Some(FieldValue::Character(Some(s))) => s.trim().to_string(),
        Some(FieldValue::Numeric(Some(f))) => f.to_string(),
        Some(FieldValue::Float(Some(f))) => f.to_string(),
        Some(FieldValue::Double(f)) => f.to_string(),
        _ => String::new(),
    }
}

fn dbf_num(rec: &dbase::Record, name: &str) -> Option<f64> {
    match rec.get(name) {
        Some(FieldValue::Numeric(Some(f))) | Some(FieldValue::Double(f)) => Some(*f),
        Some(FieldValue::Float(Some(f))) => Some(*f as f64),
        Some(FieldValue::Character(Some(s))) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Reads EDGE public school geocodes from the shapefile attribute table,
/// keeping schools whose five-digit county (`CNTY`) passes `keep`.
pub fn read_edge_public_dbf(dbf: &[u8], keep: &dyn Fn(&str) -> bool) -> Result<Vec<EdgeSchool>> {
    let file = "EDGE public school geocode attribute table";
    let mut r = dbase::Reader::new(Cursor::new(dbf)).map_err(|e| parse_err(file, e.to_string()))?;
    let fields: Vec<String> = r.fields().iter().map(|f| f.name().to_string()).collect();
    for need in ["NCESSCH", "NAME", "CNTY", "LAT", "LON"] {
        if !fields.iter().any(|f| f == need) {
            return Err(parse_err(file, format!("no {need} field")));
        }
    }
    let mut out = Vec::new();
    for rec in r.read().map_err(|e| parse_err(file, e.to_string()))? {
        let county = dbf_text(&rec, "CNTY");
        if county.len() != 5 || !keep(&county) {
            continue;
        }
        let id = dbf_text(&rec, "NCESSCH");
        let (Some(lat), Some(lon)) = (dbf_num(&rec, "LAT"), dbf_num(&rec, "LON")) else {
            return Err(parse_err(file, format!("school {id} has no coordinates")));
        };
        out.push(EdgeSchool {
            name: dbf_text(&rec, "NAME"),
            county_geoid: county,
            location: LonLat { lon, lat },
            school_year: dbf_text(&rec, "SCHOOLYEAR"),
            city: dbf_text(&rec, "CITY"),
            id,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// What [`read_pss`] returns.
#[derive(Clone, Debug, PartialEq)]
pub struct PssFile {
    /// Schools whose county passed `keep`, sorted by ID.
    pub schools: Vec<School>,
    /// Response for the states that passed `in_states` together, then for
    /// the whole file. Empty when the file has no `PFNLWT` column.
    pub response: Vec<PssResponse>,
}

/// Reads the PSS public-use CSV, keeping schools whose county
/// (`PSTANSI` + `PCNTY`) passes `keep`. Grades 9 to 12 are `P270`, `P280`,
/// `P290`, and `P300`; a blank means the grade is not offered. The total is
/// `P305`. Coordinates are `LATITUDEyy` and `LONGITUDEyy`.
pub fn read_pss_csv<R: Read>(r: R, keep: &dyn Fn(&str) -> bool) -> Result<Vec<School>> {
    Ok(read_pss(r, keep, &|_| false, "")?.schools)
}

/// Reads the PSS public-use CSV as [`read_pss_csv`] does, and measures how
/// much of the private school universe the file holds: the file lists only
/// schools that answered the survey, and each row's final weight `PFNLWT`
/// stands for the row and for similar schools that did not answer. The
/// response is summed in file order for the states whose two-digit code
/// passes `in_states` (named `states_label`) and for the whole file.
pub fn read_pss<R: Read>(
    r: R,
    keep: &dyn Fn(&str) -> bool,
    in_states: &dyn Fn(&str) -> bool,
    states_label: &str,
) -> Result<PssFile> {
    let file = "Private School Survey public-use file";
    let mut rdr = csv::ReaderBuilder::new().has_headers(true).from_reader(r);
    let h = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let col = |name: &str| {
        h.iter()
            .position(|c| c == name)
            .ok_or_else(|| parse_err(file, format!("no {name} column")))
    };
    let prefixed = |p: &str| -> Result<usize> {
        let hits: Vec<usize> = h
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.strip_prefix(p)
                    .is_some_and(|rest| rest.len() == 2 && rest.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(|(i, _)| i)
            .collect();
        match hits.as_slice() {
            [i] => Ok(*i),
            _ => Err(parse_err(
                file,
                format!("expected one {p}yy column, found {}", hits.len()),
            )),
        }
    };
    let (c_id, c_name, c_st, c_cty) = (col("PPIN")?, col("PINST")?, col("PSTANSI")?, col("PCNTY")?);
    let (c_lat, c_lon) = (prefixed("LATITUDE")?, prefixed("LONGITUDE")?);
    let c_g: Vec<usize> = ["P270", "P280", "P290", "P300"]
        .iter()
        .map(|c| col(c))
        .collect::<Result<_>>()?;
    let c_total = col("P305")?;
    // Optional columns: the final weight and the city.
    let c_weight = h.iter().position(|c| c == "PFNLWT");
    let c_city = h.iter().position(|c| c == "PCITY");
    let mut states = PssResponse {
        area: states_label.to_string(),
        ..PssResponse::default()
    };
    let mut nation = PssResponse {
        area: "the United States".to_string(),
        ..PssResponse::default()
    };
    let mut out = Vec::new();
    for (n, rec) in rdr.records().enumerate() {
        let rec = rec.map_err(|e| parse_err(file, e.to_string()))?;
        if let Some(cw) = c_weight {
            // Counted for every row, so unreadable cells here are zero, not
            // an error: a bad row elsewhere must not stop this region.
            let w: f64 = rec[cw].trim().parse().unwrap_or(0.0);
            let g: i64 = c_g
                .iter()
                .map(|&c| rec[c].trim().parse::<i64>().unwrap_or(0))
                .sum();
            let add = |t: &mut PssResponse| {
                t.schools_in_file += 1;
                t.schools_estimated += w;
                t.grades_9_12_in_file += g;
                t.grades_9_12_estimated += w * g as f64;
            };
            add(&mut nation);
            if in_states(rec[c_st].trim()) {
                add(&mut states);
            }
        }
        let county = format!("{}{}", rec[c_st].trim(), rec[c_cty].trim());
        if county.len() != 5 || !keep(&county) {
            continue;
        }
        let num = |i: usize| -> Result<Option<i64>> {
            let s = rec[i].trim();
            if s.is_empty() {
                return Ok(None);
            }
            s.parse::<i64>().map(Some).map_err(|_| {
                parse_err(
                    file,
                    format!("line {}: {:?} is not a whole number", n + 2, s),
                )
            })
        };
        let mut g = None;
        for &c in &c_g {
            if let Some(v) = num(c)? {
                g = Some(g.unwrap_or(0) + v);
            }
        }
        let coord = |i: usize| -> Result<f64> {
            rec[i].trim().parse().map_err(|_| {
                parse_err(
                    file,
                    format!("line {}: {:?} is not a coordinate", n + 2, &rec[i]),
                )
            })
        };
        out.push(School {
            id: rec[c_id].trim().to_string(),
            name: rec[c_name].trim().to_string(),
            county_geoid: county,
            location: LonLat {
                lon: coord(c_lon)?,
                lat: coord(c_lat)?,
            },
            grades_9_12: Some(g.unwrap_or(0)),
            grades_9_12_incomplete: false,
            total: num(c_total)?,
            city: c_city
                .map(|c| rec[c].trim().to_string())
                .unwrap_or_default(),
            virtual_status: None,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(PssFile {
        schools: out,
        response: if c_weight.is_some() {
            vec![states, nation]
        } else {
            Vec::new()
        },
    })
}

/// IPEDS institutional characteristics for institutions in counties that
/// pass `keep` (five-digit `COUNTYCD`, zero-padded). Administrative units
/// (`SECTOR` 0) are left out.
pub fn read_ipeds_hd<R: Read>(r: R, keep: &dyn Fn(&str) -> bool) -> Result<Vec<College>> {
    let file = "IPEDS institutional characteristics (HD)";
    let mut rdr = csv::ReaderBuilder::new().has_headers(true).from_reader(r);
    let h = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let col = |name: &str| {
        h.iter()
            .position(|c| c.trim_start_matches('\u{feff}') == name)
            .ok_or_else(|| parse_err(file, format!("no {name} column")))
    };
    let (c_id, c_name, c_cty, c_lat, c_lon, c_sector) = (
        col("UNITID")?,
        col("INSTNM")?,
        col("COUNTYCD")?,
        col("LATITUDE")?,
        col("LONGITUD")?,
        col("SECTOR")?,
    );
    // The street address, kept so a planner can see where a college with
    // several campuses was placed. A file may lack a part of it.
    let opt = |name: &str| {
        h.iter()
            .position(|c| c.trim_start_matches('\u{feff}') == name)
    };
    let (c_addr, c_city, c_st, c_zip) = (opt("ADDR"), opt("CITY"), opt("STABBR"), opt("ZIP"));
    let mut out = Vec::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| parse_err(file, e.to_string()))?;
        let cty = rec[c_cty].trim();
        let Ok(code) = cty.parse::<u32>() else {
            continue;
        };
        let county = format!("{code:05}");
        if !keep(&county) {
            continue;
        }
        let sector: i64 = rec[c_sector].trim().parse().unwrap_or(-1);
        if sector == 0 {
            continue;
        }
        // IPEDS codes missing values as -1, -2 (not applicable), or -3.
        let coord = |s: &str| -> Option<f64> {
            let v: f64 = s.trim().parse().ok()?;
            (![-1.0, -2.0, -3.0].contains(&v)).then_some(v)
        };
        let location = match (coord(&rec[c_lat]), coord(&rec[c_lon])) {
            (Some(lat), Some(lon))
                if lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat, lon) != (0.0, 0.0) =>
            {
                Some(LonLat { lon, lat })
            }
            _ => None,
        };
        let part = |c: Option<usize>| c.map(|i| rec[i].trim()).unwrap_or("");
        let state_zip = [part(c_st), part(c_zip)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let address = [part(c_addr), part(c_city), state_zip.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        out.push(College {
            unitid: rec[c_id].trim().to_string(),
            name: rec[c_name].trim().to_string(),
            address,
            county_geoid: county,
            location,
            sector,
            full_time: 0,
            part_time: 0,
            exclusively_distance: 0,
        });
    }
    out.sort_by(|a, b| a.unitid.cmp(&b.unitid));
    Ok(out)
}

/// Fall enrollment by institution from IPEDS EF A: (full-time, part-time),
/// from `EFALEVEL` 21 (full-time total) and 41 (part-time total). A missing
/// row means no students of that kind.
pub fn read_ipeds_ef_a<R: Read>(r: R) -> Result<BTreeMap<String, (i64, i64)>> {
    let file = "IPEDS fall enrollment (EF A)";
    let mut rdr = csv::ReaderBuilder::new().has_headers(true).from_reader(r);
    let h = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let col = |name: &str| {
        h.iter()
            .position(|c| c.trim_start_matches('\u{feff}') == name)
            .ok_or_else(|| parse_err(file, format!("no {name} column")))
    };
    let (c_id, c_lvl, c_tot) = (col("UNITID")?, col("EFALEVEL")?, col("EFTOTLT")?);
    let mut out: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| parse_err(file, e.to_string()))?;
        let lvl = rec[c_lvl].trim();
        if lvl != "21" && lvl != "41" {
            continue;
        }
        let n: i64 = rec[c_tot].trim().parse().unwrap_or(0);
        let e = out.entry(rec[c_id].trim().to_string()).or_default();
        if lvl == "21" {
            e.0 += n;
        } else {
            e.1 += n;
        }
    }
    Ok(out)
}

/// Students enrolled exclusively in distance education, by institution,
/// from IPEDS EF A DIST (`EFDELEV` 1, all students; `EFDEEXC`).
pub fn read_ipeds_ef_dist<R: Read>(r: R) -> Result<BTreeMap<String, i64>> {
    let file = "IPEDS fall enrollment, distance education (EF A DIST)";
    let mut rdr = csv::ReaderBuilder::new().has_headers(true).from_reader(r);
    let h = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let col = |name: &str| {
        h.iter()
            .position(|c| c.trim_start_matches('\u{feff}') == name)
            .ok_or_else(|| parse_err(file, format!("no {name} column")))
    };
    let (c_id, c_lvl, c_exc) = (col("UNITID")?, col("EFDELEV")?, col("EFDEEXC")?);
    let mut out = BTreeMap::new();
    for rec in rdr.records() {
        let rec = rec.map_err(|e| parse_err(file, e.to_string()))?;
        if rec[c_lvl].trim() == "1" {
            out.insert(
                rec[c_id].trim().to_string(),
                rec[c_exc].trim().parse().unwrap_or(0),
            );
        }
    }
    Ok(out)
}

/// The CSV member of an IPEDS zip: the revised `_rv.csv` when present (a
/// final release), else the only CSV. Returns (member name, is final).
fn ipeds_member(names: &[String]) -> Option<(String, bool)> {
    if let Some(rv) = names
        .iter()
        .find(|n| n.to_ascii_lowercase().ends_with("_rv.csv"))
    {
        return Some((rv.clone(), true));
    }
    names
        .iter()
        .find(|n| n.to_ascii_lowercase().ends_with(".csv"))
        .map(|n| (n.clone(), false))
}

fn zip_names<R: Read + std::io::Seek>(z: &zip::ZipArchive<R>) -> Vec<String> {
    crate::archive::member_names(z)
}

fn open_zip(path: &std::path::Path) -> Result<zip::ZipArchive<BufReader<std::fs::File>>> {
    let f = std::fs::File::open(path).map_err(|e| DataError::io(path, &e))?;
    zip::ZipArchive::new(BufReader::new(f))
        .map_err(|e| parse_err(&path.display().to_string(), e.to_string()))
}

fn member_reader<'a, R: Read + std::io::Seek>(
    z: &'a mut zip::ZipArchive<R>,
    name: &str,
    file: &std::path::Path,
) -> Result<Box<dyn Read + 'a>> {
    open_zip_member(z, name).map_err(|e| parse_err(&file.display().to_string(), e.to_string()))
}

fn nces_meta(title: String, vintage: String, method: String, citation: String) -> DatasetMeta {
    DatasetMeta {
        title,
        publisher: NCES_PUBLISHER.into(),
        license: NCES_TERMS.into(),
        attribution: citation,
        vintage,
        vintage_method: method,
    }
}

fn file_name_of(url: &str) -> String {
    url.rsplit('/').next().unwrap_or(url).to_string()
}

/// A cached yes-or-no answer to "does this file exist", kept beside the
/// directory listings.
#[derive(Serialize, Deserialize)]
struct ProbeRecord {
    url: String,
    exists: bool,
    retrieved_unix: i64,
    retrieved_utc: String,
}

const PROBE_MAX_AGE_S: i64 = 24 * 3600;

/// The newest IPEDS fall year with all its files, and what was passed over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpedsYearChoice {
    pub year: u16,
    /// Newer years for which a file is known not to be published yet.
    pub not_published: Vec<u16>,
    /// Newer years with no answer: the session is offline and never asked
    /// about them while online.
    pub not_known_offline: Vec<u16>,
}

/// Chooses the first of `candidates` (newest first) for which the fall
/// enrollment, distance education, and directory files all exist. `probe`
/// says whether one file (by stem, for example `EF2024A`) exists:
/// `Some(true)`, `Some(false)`, or `None` when an offline session holds no
/// cached answer. A year with no answer is skipped and listed, not treated
/// as an error, because the list of candidates starts at the clock's year:
/// without this a cache filled in December could not rebuild offline in
/// January. `Ok(None)` when no candidate has all three files.
pub fn choose_ipeds_year(
    candidates: &[u16],
    mut probe: impl FnMut(u16, &str) -> Result<Option<bool>>,
) -> Result<Option<IpedsYearChoice>> {
    let mut not_published = Vec::new();
    let mut not_known_offline = Vec::new();
    'years: for &y in candidates {
        for stem in [format!("EF{y}A"), format!("EF{y}A_DIST"), format!("HD{y}")] {
            match probe(y, &stem)? {
                Some(true) => {}
                Some(false) => {
                    not_published.push(y);
                    continue 'years;
                }
                None => {
                    not_known_offline.push(y);
                    continue 'years;
                }
            }
        }
        return Ok(Some(IpedsYearChoice {
            year: y,
            not_published,
            not_known_offline,
        }));
    }
    Ok(None)
}

impl DataSession {
    /// Whether a file exists on the server, by a one-byte range request.
    /// Online, an answer younger than a day is reused; offline, any cached
    /// answer is used, and a missing one is an error naming the file.
    pub(crate) fn probe_exists(&mut self, url: &str, what: &str) -> Result<bool> {
        let path = {
            let p = self.cache.index_path(url);
            let mut s = p.into_os_string();
            s.push(".probe.json");
            std::path::PathBuf::from(s)
        };
        let cached: Option<ProbeRecord> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .filter(|p: &ProbeRecord| p.url == url);
        if let Some(p) = &cached {
            let age = utc::unix_now() - p.retrieved_unix;
            if self.mode() == NetworkMode::Offline || (0..PROBE_MAX_AGE_S).contains(&age) {
                return Ok(p.exists);
            }
        }
        if self.mode() == NetworkMode::Offline {
            return Err(DataError::MissingFromCache {
                items: vec![MissingItem {
                    what: format!("whether {what} exists"),
                    url: url.to_string(),
                    cache_path: self.cache.relative(&path),
                    reason: None,
                }],
            });
        }
        let exists = match self.fetcher.get_range(url, 0, 0) {
            Ok(_) => true,
            Err(DataError::Http { status: 404, .. }) => false,
            Err(e) => return Err(e),
        };
        let now = utc::unix_now();
        let rec = ProbeRecord {
            url: url.to_string(),
            exists,
            retrieved_unix: now,
            retrieved_utc: utc::format_rfc3339(now),
        };
        write_atomic(
            &path,
            serde_json::to_string_pretty(&rec)
                .expect("probe serializes")
                .as_bytes(),
        )?;
        Ok(exists)
    }

    /// Public schools in the region: EDGE locations joined to CCD grade 9 to
    /// 12 membership for the newest school year with a membership file.
    pub fn public_schools(
        &mut self,
        region: &Region,
        opts: SchoolOptions,
    ) -> Result<PublicSchools> {
        // 1. Membership: newest CCD year with a school membership data file.
        let lookup = self.index_text(CCD_LOOKUP, "CCD school year list", Expect::Json)?;
        let years = parse_ccd_years(&lookup.text)?;
        // (fall year, membership zip URL, version, catalog evidence,
        // characteristics zip URL and version when the catalog lists one).
        type CcdChoice = (u16, String, String, String, Option<(String, String)>);
        let mut chosen: Option<CcdChoice> = None;
        let mut skipped = Vec::new();
        for &(id, fall) in &years {
            if let YearChoice::Year(y) = opts.year {
                if fall != y {
                    continue;
                }
            } else if years.first().is_some_and(|f| f.1 >= fall + LOOKBACK_YEARS) {
                break;
            }
            let url = format!("{CCD_FILES}{id}/0/0/0");
            let list = self.index_text(
                &url,
                &format!("CCD file list for {}", school_year_label(fall)),
                Expect::Json,
            )?;
            match find_ccd_membership(&list.text)? {
                Some((zip_url, version)) => {
                    let chars = find_ccd_school_file(&list.text, CCD_CHARACTERISTICS_COMPONENT)?;
                    chosen = Some((fall, zip_url, version, list.describe(), chars));
                    break;
                }
                None => skipped.push(school_year_label(fall)),
            }
        }
        let Some((fall, zip_url, version, evidence, chars)) = chosen else {
            return Err(DataError::VintageNotFound {
                what: "a CCD school membership file".into(),
                looked_in: CCD_LOOKUP.into(),
            });
        };
        let label = school_year_label(fall);
        let method = format!(
            "{}: newest school year in the CCD catalog ({}) with a school membership data file{}; {evidence}",
            match opts.year {
                YearChoice::Year(_) => "set by the caller",
                YearChoice::Latest => "latest",
            },
            lookup.describe(),
            if skipped.is_empty() {
                String::new()
            } else {
                format!(
                    "; newer year(s) {} have no membership file yet",
                    skipped.join(", ")
                )
            }
        );
        let zip_name = file_name_of(&zip_url);
        let membership_spec = FileSpec {
            dataset_id: "nces-ccd-school-membership".into(),
            file_name: zip_name.clone(),
            url: zip_url.clone(),
            with_key: false,
            expect: Expect::Data,
            label: format!("CCD school membership, {label} (national, about 200 MB)"),
            meta: nces_meta(
                format!(
                    "Common Core of Data, public school membership by grade, {label} ({version})"
                ),
                label.clone(),
                method.clone(),
                format!(
                    "U.S. Department of Education, National Center for Education Statistics, Common Core of Data \
                     (CCD), Public Elementary/Secondary School Universe Survey, {label}, {version}; accessed {{accessed}}."
                ),
            ),
            checksum: None,
        };
        let extract_spec = FileSpec {
            dataset_id: "nces-ccd-membership-grades-9-12".into(),
            file_name: format!("ccd_membership_{}_grades_9_12.csv", school_year_code(fall)),
            url: zip_url.clone(),
            with_key: false,
            expect: Expect::Data,
            label: format!("CCD grade 9 to 12 membership extract, {label}"),
            meta: nces_meta(
                format!(
                    "Common Core of Data, grade 9 to 12 membership by school, {label} (extract)"
                ),
                label.clone(),
                method.clone(),
                format!(
                    "Extract of: U.S. Department of Education, National Center for Education Statistics, Common Core \
                     of Data (CCD), Public Elementary/Secondary School Universe Survey, {label}, {version}; accessed {{accessed}}."
                ),
            ),
            checksum: None,
        };
        let grades = match self.cached(&extract_spec) {
            Some(cf) => {
                let text =
                    std::fs::read_to_string(&cf.path).map_err(|e| DataError::io(&cf.path, &e))?;
                self.add_record(cf.record);
                read_grade_extract(&text)?
            }
            None => {
                let files = self.ensure_files(std::slice::from_ref(&membership_spec))?;
                let zpath = files[0].path.clone();
                let mut z = open_zip(&zpath)?;
                let names = zip_names(&z);
                let csv_name = names
                    .iter()
                    .find(|n| n.to_ascii_lowercase().ends_with(".csv"))
                    .cloned()
                    .ok_or_else(|| parse_err(&zip_name, "no CSV inside"))?;
                let m = read_ccd_membership(member_reader(&mut z, &csv_name, &zpath)?)?;
                let text = write_grade_extract(&m);
                self.store_extract(
                    &extract_spec,
                    text.as_bytes(),
                    ExtractSource {
                        source_url: zip_url.clone(),
                        source_size_bytes: files[0].record.size_bytes,
                        source_last_modified: None,
                        byte_ranges: vec![],
                        method: format!(
                            "Read every row of {csv_name}; for each school, summed STUDENT_COUNT over the rows with \
                             TOTAL_INDICATOR \"Subtotal 4 - By Grade\" and GRADE \"Grade 9\" to \"Grade 12\", and \
                             kept the \"Education Unit Total\" row. Blank counts are left out."
                        ),
                    },
                    vec![format!("{} schools", m.len())],
                )?;
                m
            }
        };

        // 1b. Virtual status: the CCD school characteristics file of the same
        // school year. A fully virtual school's students do not travel to
        // the address it is listed at, so the land-use builder leaves it out.
        let mut characteristics = None;
        let mut virtual_codes: BTreeMap<String, String> = BTreeMap::new();
        match &chars {
            Some((chars_url, chars_version)) => {
                let chars_name = file_name_of(chars_url);
                let spec = FileSpec {
                    dataset_id: "nces-ccd-school-characteristics".into(),
                    file_name: chars_name.clone(),
                    url: chars_url.clone(),
                    with_key: false,
                    expect: Expect::Data,
                    label: format!("CCD school characteristics, {label} (national, about 6 MB)"),
                    meta: nces_meta(
                        format!(
                            "Common Core of Data, public school characteristics (virtual status), {label} ({chars_version})"
                        ),
                        label.clone(),
                        format!(
                            "the school characteristics data file listed with the membership file for {label}; {evidence}"
                        ),
                        format!(
                            "U.S. Department of Education, National Center for Education Statistics, Common Core of Data \
                             (CCD), Public Elementary/Secondary School Universe Survey, {label}, {chars_version}; accessed {{accessed}}."
                        ),
                    ),
                    checksum: None,
                };
                let files = self.ensure_files(&[spec])?;
                let zpath = files[0].path.clone();
                let mut z = open_zip(&zpath)?;
                let csv_name = zip_names(&z)
                    .into_iter()
                    .find(|n| n.to_ascii_lowercase().ends_with(".csv"))
                    .ok_or_else(|| parse_err(&chars_name, "no CSV inside"))?;
                match read_ccd_characteristics(member_reader(&mut z, &csv_name, &zpath)?)? {
                    Some(m) => {
                        virtual_codes = m;
                        characteristics = Some(format!("{label} ({chars_version})"));
                    }
                    None => self.add_notice(
                        "nces-ccd-school-characteristics",
                        Severity::Warning,
                        format!(
                            "The CCD school characteristics file for {label} has no VIRTUAL column, so schools that \
                             teach only online cannot be told apart from schools students travel to."
                        ),
                    ),
                }
            }
            None => self.add_notice(
                "nces-ccd-school-membership",
                Severity::Warning,
                format!(
                    "The CCD catalog lists no school characteristics file for {label}, so schools that teach only \
                     online cannot be told apart from schools students travel to."
                ),
            ),
        }

        // 2. Locations: EDGE public school geocodes for the same school year,
        // or the newest earlier one the EDGE page links.
        let page = self.index_text(EDGE_PAGE, "EDGE school locations page", Expect::Html)?;
        let edge_years = linked_school_years(&page.text, "EDGE_GEOCODE_PUBLICSCH_", ".zip");
        let geo_fall = edge_years
            .range(..=fall)
            .next_back()
            .copied()
            .ok_or_else(|| DataError::VintageNotFound {
                what: format!("EDGE public school geocodes for {label} or earlier"),
                looked_in: EDGE_PAGE.into(),
            })?;
        let geo_label = school_year_label(geo_fall);
        let geo_name = format!("EDGE_GEOCODE_PUBLICSCH_{}.zip", school_year_code(geo_fall));
        let geo_spec = FileSpec {
            dataset_id: "nces-edge-public-school-geocodes".into(),
            file_name: geo_name.clone(),
            url: format!("{EDGE_DATA}{geo_name}"),
            with_key: false,
            expect: Expect::Data,
            label: format!("EDGE public school locations, {geo_label}"),
            meta: nces_meta(
                format!("EDGE public school geocodes, {geo_label}"),
                geo_label.clone(),
                format!(
                    "the school year of the CCD membership file ({label}) or the newest earlier one linked (outside \
                     comments) at {}",
                    page.describe()
                ),
                format!(
                    "U.S. Department of Education, National Center for Education Statistics, Education Demographic \
                     and Geographic Estimates (EDGE), Public School Locations {geo_label}; accessed {{accessed}}."
                ),
            ),
            checksum: None,
        };
        let files = self.ensure_files(&[geo_spec])?;
        let zpath = files[0].path.clone();
        let mut outer = open_zip(&zpath)?;
        let inner_name = zip_names(&outer)
            .into_iter()
            .find(|n| n.to_ascii_lowercase().ends_with(".zip"))
            .ok_or_else(|| parse_err(&geo_name, "no shapefile zip inside"))?;
        let mut inner_bytes = Vec::new();
        member_reader(&mut outer, &inner_name, &zpath)?
            .read_to_end(&mut inner_bytes)
            .map_err(|e| DataError::io(&zpath, &e))?;
        let mut inner = zip::ZipArchive::new(Cursor::new(inner_bytes))
            .map_err(|e| parse_err(&inner_name, e.to_string()))?;
        let dbf_name = zip_names(&inner)
            .into_iter()
            .find(|n| n.to_ascii_lowercase().ends_with(".dbf"))
            .ok_or_else(|| parse_err(&inner_name, "no .dbf inside"))?;
        let mut dbf = Vec::new();
        member_reader(&mut inner, &dbf_name, &zpath)?
            .read_to_end(&mut dbf)
            .map_err(|e| DataError::io(&zpath, &e))?;
        let located = read_edge_public_dbf(&dbf, &|c| region.contains_geoid(c))?;
        let mut without = 0;
        let schools = located
            .into_iter()
            .map(|s| {
                let g = grades.get(&s.id).copied();
                if g.is_none() {
                    without += 1;
                }
                School {
                    virtual_status: virtual_codes.get(&s.id).cloned(),
                    city: s.city,
                    id: s.id,
                    name: s.name,
                    county_geoid: s.county_geoid,
                    location: s.location,
                    grades_9_12: g.map(|g| g.g9_12),
                    grades_9_12_incomplete: g.is_some_and(|g| g.g9_12_blank > 0),
                    total: g.and_then(|g| g.total),
                }
            })
            .collect();
        if geo_fall != fall {
            self.add_notice(
                "nces-edge-public-school-geocodes",
                Severity::Info,
                format!(
                    "Public school locations are from {geo_label}, the newest EDGE release; enrollment is from {label}. \
                     Schools that opened in between have enrollment but no location and are left out."
                ),
            );
        }
        Ok(PublicSchools {
            membership_year: label,
            geocode_year: geo_label,
            schools,
            without_membership: without,
            characteristics,
        })
    }

    /// Private schools in the region from the newest Private School Survey
    /// public-use file. Requires the caller to have shown the user the NCES
    /// Data Usage Agreement ([`NCES_DATA_USAGE_AGREEMENT`]) and to set
    /// `accept_nces_data_usage_agreement`.
    pub fn private_schools(
        &mut self,
        region: &Region,
        opts: SchoolOptions,
    ) -> Result<PrivateSchools> {
        if !opts.accept_nces_data_usage_agreement {
            return Err(DataError::Invalid(format!(
                "the Private School Survey file is distributed under the NCES Data Usage Agreement, which the user \
                 must accept first: {NCES_DATA_USAGE_AGREEMENT}"
            )));
        }
        let page = self.index_text(PSS_PAGE, "Private School Survey data page", Expect::Html)?;
        let years = linked_school_years(&page.text, "pss", "_pu_csv.zip");
        let fall = match opts.year {
            YearChoice::Year(y) => years.range(..=y).next_back().copied(),
            YearChoice::Latest => years.iter().next_back().copied(),
        }
        .ok_or_else(|| DataError::VintageNotFound {
            what: "a Private School Survey public-use CSV file".into(),
            looked_in: PSS_PAGE.into(),
        })?;
        let label = school_year_label(fall);
        let name = format!("pss{}_pu_csv.zip", school_year_code(fall));
        let spec = FileSpec {
            dataset_id: "nces-pss-public-use".into(),
            file_name: name.clone(),
            url: format!("{PSS_ZIP}{name}"),
            with_key: false,
            expect: Expect::Data,
            label: format!("Private School Survey, {label}"),
            meta: DatasetMeta {
                title: format!("Private School Universe Survey (PSS) public-use file, {label}"),
                publisher: NCES_PUBLISHER.into(),
                license: format!("{NCES_TERMS} Downloaded under the {NCES_DATA_USAGE_AGREEMENT}"),
                attribution: format!(
                    "U.S. Department of Education, National Center for Education Statistics, Private School Universe \
                     Survey (PSS), {label}; accessed {{accessed}}."
                ),
                vintage: label.clone(),
                vintage_method: format!("newest public-use CSV file linked at {}", page.describe()),
            },
            checksum: None,
        };
        let files = self.ensure_files(&[spec])?;
        let zpath = files[0].path.clone();
        let mut z = open_zip(&zpath)?;
        let csv_name = zip_names(&z)
            .into_iter()
            .find(|n| n.to_ascii_lowercase().ends_with(".csv"))
            .ok_or_else(|| parse_err(&name, "no CSV inside"))?;
        let states = region.states();
        let states_label = states
            .iter()
            .map(|s| s.name())
            .collect::<Vec<_>>()
            .join(", ");
        let pss = read_pss(
            member_reader(&mut z, &csv_name, &zpath)?,
            &|c| region.contains_geoid(c),
            &|st| states.iter().any(|s| s.code() == st),
            &states_label,
        )?;
        Ok(PrivateSchools {
            survey_year: label,
            schools: pss.schools,
            response: pss.response,
        })
    }

    /// Colleges in the region with fall full-time and part-time enrollment
    /// and the count enrolled only in distance education, from the newest
    /// IPEDS fall enrollment release.
    pub fn colleges(&mut self, region: &Region, year: YearChoice) -> Result<Colleges> {
        let this_year: u16 = utc::now_rfc3339()
            .get(..4)
            .and_then(|y| y.parse().ok())
            .ok_or_else(|| DataError::Invalid("the system clock gives no year".into()))?;
        let candidates: Vec<u16> = match year {
            YearChoice::Year(y) => vec![y],
            YearChoice::Latest => (this_year.saturating_sub(LOOKBACK_YEARS)..=this_year)
                .rev()
                .collect(),
        };
        // Offline, a year the cache holds no answer for is skipped, so a
        // cache filled in one calendar year still rebuilds in the next.
        let offline = self.mode() == NetworkMode::Offline;
        let mut first_unanswered: Option<DataError> = None;
        let choice = choose_ipeds_year(&candidates, |_, stem| {
            match self.probe_exists(
                &format!("{IPEDS_FILES}{stem}.zip"),
                &format!("IPEDS {stem}"),
            ) {
                Ok(exists) => Ok(Some(exists)),
                Err(e @ DataError::MissingFromCache { .. }) if offline => {
                    first_unanswered.get_or_insert(e);
                    Ok(None)
                }
                Err(e) => Err(e),
            }
        })?;
        let Some(choice) = choice else {
            return Err(first_unanswered.unwrap_or(DataError::VintageNotFound {
                what: "IPEDS fall enrollment, distance education, and directory files for one year"
                    .into(),
                looked_in: IPEDS_FILES.into(),
            }));
        };
        let y = choice.year;
        let years = |v: &[u16]| v.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
        if !choice.not_known_offline.is_empty() {
            self.add_notice(
                "nces-ipeds-ef-a",
                Severity::Info,
                format!(
                    "Working offline, the cache holds no answer on whether IPEDS has published files for {}. College \
                     enrollment is from fall {y}, the newest year the cache knows. Go online once to check for a newer \
                     release.",
                    years(&choice.not_known_offline)
                ),
            );
        }
        let method = format!(
            "newest fall year for which HD{y}.zip, EF{y}A.zip, and EF{y}A_DIST.zip exist under {IPEDS_FILES} \
             (found by one-byte range requests){}{}",
            if choice.not_published.is_empty() {
                String::new()
            } else {
                format!("; not yet published for {}", years(&choice.not_published))
            },
            if choice.not_known_offline.is_empty() {
                String::new()
            } else {
                format!(
                    "; offline with no cached answer for {}, skipped",
                    years(&choice.not_known_offline)
                )
            }
        );
        let spec = |id: &str, stem: &str, title: String| FileSpec {
            dataset_id: id.to_string(),
            file_name: format!("{stem}.zip"),
            url: format!("{IPEDS_FILES}{stem}.zip"),
            with_key: false,
            expect: Expect::Data,
            label: title.clone(),
            meta: DatasetMeta {
                license: IPEDS_TERMS.into(),
                ..nces_meta(
                    title,
                    y.to_string(),
                    method.clone(),
                    format!(
                        "U.S. Department of Education, National Center for Education Statistics, Integrated \
                         Postsecondary Education Data System (IPEDS), {stem}; accessed {{accessed}}."
                    ),
                )
            },
            checksum: None,
        };
        let specs = vec![
            spec(
                "nces-ipeds-hd",
                &format!("HD{y}"),
                format!("IPEDS institutional characteristics, {y}"),
            ),
            spec(
                "nces-ipeds-ef-a",
                &format!("EF{y}A"),
                format!("IPEDS fall enrollment, fall {y}"),
            ),
            spec(
                "nces-ipeds-ef-a-dist",
                &format!("EF{y}A_DIST"),
                format!("IPEDS fall enrollment by distance education status, fall {y}"),
            ),
        ];
        let files = self.ensure_files(&specs)?;
        let mut finals = Vec::new();
        let mut read = |i: usize| -> Result<(zip::ZipArchive<BufReader<std::fs::File>>, String)> {
            let z = open_zip(&files[i].path)?;
            let (m, fin) = ipeds_member(&zip_names(&z))
                .ok_or_else(|| parse_err(&specs[i].file_name, "no CSV inside"))?;
            finals.push(fin);
            Ok((z, m))
        };
        let (mut zhd, mhd) = read(0)?;
        let (mut zef, mef) = read(1)?;
        let (mut zdi, mdi) = read(2)?;
        let mut colleges = read_ipeds_hd(member_reader(&mut zhd, &mhd, &files[0].path)?, &|c| {
            region.contains_geoid(c)
        })?;
        let ef = read_ipeds_ef_a(member_reader(&mut zef, &mef, &files[1].path)?)?;
        let dist = read_ipeds_ef_dist(member_reader(&mut zdi, &mdi, &files[2].path)?)?;
        for c in &mut colleges {
            let (ft, pt) = ef.get(&c.unitid).copied().unwrap_or((0, 0));
            c.full_time = ft;
            c.part_time = pt;
            c.exclusively_distance = dist.get(&c.unitid).copied().unwrap_or(0);
        }
        colleges.retain(|c| c.full_time + c.part_time > 0);
        Ok(Colleges {
            fall_year: y,
            release: if finals.iter().all(|f| *f) {
                "final".into()
            } else {
                "provisional".into()
            },
            colleges,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existence_probes_do_not_reuse_another_url() {
        use crate::fetch::tests::{Script, ok};
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("probe-collision");
        let first = "https://h.test/a?x=1";
        let second = "https://h.test/a_x_1";
        let script = Script::new(vec![ok(404, vec![], b""), ok(200, vec![], b"data")]);
        let mut s = session(&script, &root, NetworkMode::Online);
        assert_eq!(s.cache.index_path(first), s.cache.index_path(second));
        assert!(!s.probe_exists(first, "first file").unwrap());
        assert!(s.probe_exists(second, "second file").unwrap());
        s.set_mode(NetworkMode::Offline);
        assert!(matches!(
            s.probe_exists(first, "first file"),
            Err(DataError::MissingFromCache { .. })
        ));
        assert_eq!(script.requests().len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn year_labels_and_page_links() {
        assert_eq!(school_year_label(2024), "2024-25");
        assert_eq!(school_year_label(1999), "1999-00");
        assert_eq!(school_year_code(2024), "2425");
        assert_eq!(school_year_code(1999), "9900");
        let page = r#"<a href="/programs/edge/data/EDGE_GEOCODE_PUBLICSCH_2324.zip">x</a>
            <a href="/programs/edge/data/EDGE_GEOCODE_PUBLICSCH_2425.zip">y</a>
            <!-- <a href="~/data/EDGE_GEOCODE_PUBLICSCH_2526.zip">not yet</a> -->
            <a href="/programs/edge/data/EDGE_GEOCODE_PUBLICSCH_1516.zip">z</a>
            EDGE_GEOCODE_PUBLICSCH_2427.zip"#;
        let y = linked_school_years(page, "EDGE_GEOCODE_PUBLICSCH_", ".zip");
        assert_eq!(y.into_iter().collect::<Vec<_>>(), vec![2015, 2023, 2024]);
        let pss = r#"<a href="zip/pss2122_pu_csv.zip">a</a><a href="zip/pss2324_pu_csv.zip">b</a><a href="zip/pss2324_pu_sav.zip">c</a>"#;
        assert_eq!(
            linked_school_years(pss, "pss", "_pu_csv.zip")
                .into_iter()
                .collect::<Vec<_>>(),
            vec![2021, 2023]
        );
        assert_eq!(strip_html_comments("a<!-- b -->c<!-- d"), "ac");
    }

    /// A page cut off just after a file-name prefix, or with a multibyte
    /// character within four bytes of one, yields no year and no panic.
    #[test]
    fn page_links_survive_truncated_and_non_ascii_text() {
        let none = BTreeSet::new();
        for (html, prefix, suffix) in [
            ("<a href=\"zip/pss23", "pss", "_pu_csv.zip"),
            ("see /surveys/pss", "pss", "_pu_csv.zip"),
            ("pss/ \u{2013} data", "pss", "_pu_csv.zip"),
            ("pss\u{e9}\u{e9}\u{e9}", "pss", "_pu_csv.zip"),
            (
                "<a href=\"/programs/edge/data/EDGE_GEOCODE_PUBLICSCH_24",
                "EDGE_GEOCODE_PUBLICSCH_",
                ".zip",
            ),
        ] {
            assert_eq!(linked_school_years(html, prefix, suffix), none, "{html:?}");
        }
        // A link after the troublesome text is still found.
        let page = "pss/ \u{2013} <a href=\"zip/pss2324_pu_csv.zip\">x</a> pss";
        assert_eq!(
            linked_school_years(page, "pss", "_pu_csv.zip")
                .into_iter()
                .collect::<Vec<_>>(),
            vec![2023]
        );
    }

    #[test]
    fn ccd_catalog_parsing() {
        let lookup = r#"{"schoolYears":[{"schoolYearShort":null,"id":0,"name":"Select a Year"},
            {"schoolYearShort":"2024","id":39,"name":"2024 - 2025"},
            {"schoolYearShort":"2025","id":40,"name":"2025 - 2026"}]}"#;
        assert_eq!(
            parse_ccd_years(lookup).unwrap(),
            vec![(40, 2025), (39, 2024)]
        );
        let files = r#"{"selectionGroupModels":[{"titleGroups":[{"elementGroups":[{"componentGroups":[
            {"files":[{"level":"School","elementType":"Data File","fileURL":"https://nces.ed.gov/ccd/Data/zip/ccd_sch_029_2425_w_1a_073025.zip","component":"Directory","version":"v.2a"}]},
            {"files":[{"level":"School","elementType":"Data File","fileURL":"https://nces.ed.gov/ccd/Data/zip/ccd_sch_052_2425_l_1a_073025.zip","component":"Membership","version":"v.2a"}]},
            {"files":[{"level":"School","elementType":"Documentation","fileURL":"https://nces.ed.gov/ccd/xls/SY_2024-25_SCH_Membership_Companion.xlsx","component":"Membership","version":"v.2a"}]}
            ]}]}]}]}"#;
        assert_eq!(
            find_ccd_membership(files).unwrap(),
            Some((
                "https://nces.ed.gov/ccd/Data/zip/ccd_sch_052_2425_l_1a_073025.zip".to_string(),
                "v.2a".to_string()
            ))
        );
        let none = r#"{"selectionGroupModels":[{"files":[{"level":"School","elementType":"Data File","fileURL":"https://x/dir.zip","component":"Directory"}]}]}"#;
        assert_eq!(find_ccd_membership(none).unwrap(), None);
    }

    const CCD: &str = "SCHOOL_YEAR,FIPST,NCESSCH,GRADE,RACE_ETHNICITY,SEX,STUDENT_COUNT,TOTAL_INDICATOR,DMS_FLAG\n\
        2024-2025,50,500001000001,Grade 9,No Category Codes,No Category Codes,100,Subtotal 4 - By Grade,Reported\n\
        2024-2025,50,500001000001,Grade 10,No Category Codes,No Category Codes,90,Subtotal 4 - By Grade,Reported\n\
        2024-2025,50,500001000001,Grade 9,White,Female,40,Category Set A - By Race/Ethnicity; Sex; Grade,Reported\n\
        2024-2025,50,500001000001,Grade 8,No Category Codes,No Category Codes,70,Subtotal 4 - By Grade,Reported\n\
        2024-2025,50,500001000001,No Category Codes,No Category Codes,No Category Codes,260,Education Unit Total,Reported\n\
        2024-2025,50,500001000002,Grade 3,No Category Codes,No Category Codes,25,Subtotal 4 - By Grade,Reported\n\
        2024-2025,50,500001000002,Grade 12,No Category Codes,No Category Codes,,Subtotal 4 - By Grade,Suppressed\n\
        2024-2025,50,500001000002,No Category Codes,No Category Codes,No Category Codes,25,Education Unit Total,Reported\n";

    #[test]
    fn ccd_membership_sums_grades_9_to_12() {
        let m = read_ccd_membership(CCD.as_bytes()).unwrap();
        assert_eq!(
            m["500001000001"],
            GradeCounts {
                g9_12: 190,
                g9_12_blank: 0,
                total: Some(260)
            }
        );
        // A suppressed grade 12 count is flagged, not counted.
        assert_eq!(
            m["500001000002"],
            GradeCounts {
                g9_12: 0,
                g9_12_blank: 1,
                total: Some(25)
            }
        );
        // An elementary school has no grade 9-12 rows: zero, nothing blank.
        let elem = CCD.replace(
            "Grade 12,No Category Codes,No Category Codes,,",
            "Grade 4,No Category Codes,No Category Codes,5,",
        );
        assert_eq!(
            read_ccd_membership(elem.as_bytes()).unwrap()["500001000002"].g9_12_blank,
            0
        );
        let back = read_grade_extract(&write_grade_extract(&m)).unwrap();
        assert_eq!(back, m);
        let bad = CCD.replace(",100,", ",1x0,");
        assert!(read_ccd_membership(bad.as_bytes()).is_err());
    }

    #[test]
    fn pss_reads_grades_and_builds_county() {
        let csv = "PPIN,PINST,PSTANSI,PCNTY,PCNTY24,LATITUDE24,LONGITUDE24,P265,P270,P280,P290,P300,P305\n\
            A0000001,ROCK POINT SCHOOL,50,007,00750,44.49,-73.22,1,10,12,11,9,42\n\
            A0000002,LITTLE SCHOOL,50,007,00750,44.40,-73.10,2,,,,,30\n\
            A0000003,ELSEWHERE,50,011,01150,44.90,-73.00,1,1,1,1,1,4\n";
        let s = read_pss_csv(csv.as_bytes(), &|c| c == "50007").unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].county_geoid, "50007");
        assert_eq!(s[0].grades_9_12, Some(42));
        assert_eq!(s[0].total, Some(42));
        assert_eq!(
            s[1].grades_9_12,
            Some(0),
            "grades not offered count as zero"
        );
        assert_eq!(
            s[0].location,
            LonLat {
                lon: -73.22,
                lat: 44.49
            }
        );
        let two_lat = csv.replace("PCNTY24", "LATITUDE23");
        assert!(read_pss_csv(two_lat.as_bytes(), &|_| true).is_err());
    }

    #[test]
    fn ipeds_files_join() {
        let hd = "\u{feff}UNITID,INSTNM,ADDR,CITY,STABBR,ZIP,FIPS,COUNTYCD,LATITUDE,LONGITUD,SECTOR\n\
            231174,University of Vermont,85 South Prospect Street,Burlington,VT,05405,50,50007,44.4779,-73.1965,1\n\
            999999,Central Office,1 Main St,Montpelier,VT,05602,50,50007,44.4,-73.2,0\n\
            100654,Alabama A & M University,4900 Meridian Street,Normal,AL,35762,1,1089,34.78,-86.57,1\n\
            231147,Champlain College,,Burlington,VT,,50,50007,-3,-3,2\n";
        let mut c = read_ipeds_hd(hd.as_bytes(), &|g| g.starts_with("50")).unwrap();
        assert_eq!(c.len(), 2, "administrative unit and other state left out");
        assert_eq!(c[1].unitid, "231174");
        assert_eq!(c[1].county_geoid, "50007");
        // The one address IPEDS lists, with empty parts left out.
        assert_eq!(
            c[1].address,
            "85 South Prospect Street, Burlington, VT 05405"
        );
        assert_eq!(c[0].address, "Burlington, VT");
        // A file with no address columns still reads; the address is empty.
        let bare =
            "UNITID,INSTNM,COUNTYCD,LATITUDE,LONGITUD,SECTOR\n1,X College,50007,44.4,-73.2,2\n";
        assert_eq!(
            read_ipeds_hd(bare.as_bytes(), &|_| true).unwrap()[0].address,
            ""
        );
        assert!(
            c[0].location.is_none(),
            "negative latitude means no location"
        );
        let alabama = read_ipeds_hd(hd.as_bytes(), &|g| g == "01089").unwrap();
        assert_eq!(
            alabama[0].county_geoid, "01089",
            "county code is zero-padded"
        );
        let ef = "UNITID,EFALEVEL,LINE,SECTION,LSTUDY,XEFTOTLT,EFTOTLT\n\
            231174,1,29,3,4,R,14476\n231174,21,14,1,4,R,13290\n231174,41,28,2,4,R,1186\n\
            231147,21,14,1,4,R,2000\n";
        let ef = read_ipeds_ef_a(ef.as_bytes()).unwrap();
        assert_eq!(ef["231174"], (13290, 1186));
        assert_eq!(ef["231147"], (2000, 0));
        let dist = "UNITID,EFDELEV,XEFDETOT,EFDETOT,XEFDEEXC,EFDEEXC\n231174,1,R,14476,R,456\n231174,2,R,12276,R,226\n";
        let dist = read_ipeds_ef_dist(dist.as_bytes()).unwrap();
        assert_eq!(dist["231174"], 456);
        c[1].full_time = 13290;
        c[1].part_time = 1186;
        c[1].exclusively_distance = 456;
        assert!((c[1].in_person_share() - (14476.0 - 456.0) / 14476.0).abs() < 1e-15);
        assert_eq!(
            ipeds_member(&["hd2023.csv".into(), "hd2023_rv.csv".into()]),
            Some(("hd2023_rv.csv".into(), true))
        );
        assert_eq!(
            ipeds_member(&["ef2024a.csv".into()]),
            Some(("ef2024a.csv".into(), false))
        );
    }

    #[test]
    fn ccd_characteristics_file_and_virtual_codes() {
        // The live catalog pads this component's name with a space.
        let files = r#"{"selectionGroupModels":[{"files":[
            {"level":"School","elementType":"Data File","fileURL":"https://nces.ed.gov/ccd/Data/zip/ccd_sch_129_2425_w_1a_073025.zip","component":"School Characteristics ","version":"v.2a"},
            {"level":"School","elementType":"Documentation","fileURL":"https://nces.ed.gov/ccd/xls/SY_2024-25_School_CCD_School_Companion_2026-005d.xlsx","component":"School Characteristics ","version":"v.2a"},
            {"level":"School","elementType":"Data File","fileURL":"https://nces.ed.gov/ccd/Data/zip/ccd_sch_052_2425_l_1a_073025.zip","component":"Membership","version":"v.2a"}]}]}"#;
        assert_eq!(
            find_ccd_school_file(files, CCD_CHARACTERISTICS_COMPONENT).unwrap(),
            Some((
                "https://nces.ed.gov/ccd/Data/zip/ccd_sch_129_2425_w_1a_073025.zip".to_string(),
                "v.2a".to_string()
            ))
        );
        assert!(
            find_ccd_membership(files)
                .unwrap()
                .unwrap()
                .0
                .contains("ccd_sch_052")
        );
        assert_eq!(find_ccd_school_file(files, "Staff").unwrap(), None);

        // The 2024-25 layout, cut to the columns that matter.
        let csv = "SCHOOL_YEAR,FIPST,NCESSCH,SHARED_TIME,VIRTUAL,VIRTUAL_TEXT\n\
            2024-2025,48,482217012918,No,FULLVIRTUAL,Exclusively virtual\n\
            2024-2025,42,420007100534,No,FACEVIRTUAL,Primarily virtual\n\
            2024-2025,50,500039500120,No,NOTVIRTUAL,No virtual instruction\n\
            2024-2025,50,500039600082,No, Not reported ,Not reported\n";
        let m = read_ccd_characteristics(csv.as_bytes()).unwrap().unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(m["482217012918"], "FULLVIRTUAL");
        assert_eq!(m["500039600082"], "Not reported", "codes are trimmed");
        let school = |id: &str| School {
            id: id.into(),
            name: String::new(),
            county_geoid: String::new(),
            location: LonLat { lon: 0.0, lat: 0.0 },
            grades_9_12: Some(1),
            grades_9_12_incomplete: false,
            total: Some(1),
            city: String::new(),
            virtual_status: m.get(id).cloned(),
        };
        assert!(school("482217012918").is_fully_virtual());
        assert!(!school("482217012918").is_primarily_virtual());
        assert!(school("420007100534").is_primarily_virtual());
        assert!(!school("420007100534").is_fully_virtual());
        assert!(!school("500039500120").is_fully_virtual());
        assert!(
            !school("999999999999").is_fully_virtual(),
            "no record is not virtual"
        );
        // A file from before the code was collected: no codes, not an error.
        assert_eq!(
            read_ccd_characteristics("NCESSCH,SHARED_TIME\n1,No\n".as_bytes()).unwrap(),
            None
        );
        assert!(read_ccd_characteristics("SCHOOL,VIRTUAL\n1,No\n".as_bytes()).is_err());
    }

    #[test]
    fn pss_measures_the_response_gap() {
        let csv = "PFNLWT,PPIN,PINST,PCITY,PSTANSI,PCNTY,LATITUDE24,LONGITUDE24,P270,P280,P290,P300,P305\n\
            1.5,A1,ROCK POINT SCHOOL,BURLINGTON,50,007,44.49,-73.22,10,12,11,9,42\n\
            1.25,A2,LITTLE SCHOOL,ESSEX,50,007,44.40,-73.10,,,,,30\n\
            2,A3,ELSEWHERE IN VERMONT,RUTLAND,50,021,43.6,-72.97,1,1,1,1,4\n\
            1,A4,OTHER STATE,KEENE,33,005,42.9,-72.3,25,25,25,25,100\n";
        let f = read_pss(
            csv.as_bytes(),
            &|c| c == "50007",
            &|st| st == "50",
            "Vermont",
        )
        .unwrap();
        assert_eq!(f.schools.len(), 2);
        assert_eq!(f.schools[0].city, "BURLINGTON");
        assert_eq!(f.schools[0].virtual_status, None);
        let (vt, us) = (&f.response[0], &f.response[1]);
        // Vermont: three schools standing for 1.5 + 1.25 + 2 = 4.75, and
        // 42 + 0 + 4 = 46 students standing for 1.5 x 42 + 2 x 4 = 71.
        assert_eq!(
            vt,
            &PssResponse {
                area: "Vermont".into(),
                schools_in_file: 3,
                schools_estimated: 4.75,
                grades_9_12_in_file: 46,
                grades_9_12_estimated: 71.0,
            }
        );
        assert_eq!(
            us,
            &PssResponse {
                area: "the United States".into(),
                schools_in_file: 4,
                schools_estimated: 5.75,
                grades_9_12_in_file: 146,
                grades_9_12_estimated: 171.0,
            }
        );
        // The older wrapper returns the same schools.
        assert_eq!(
            read_pss_csv(csv.as_bytes(), &|c| c == "50007").unwrap(),
            f.schools
        );
        // A file with no weight column gives no response figures.
        let no_weight = csv
            .lines()
            .map(|l| l.split_once(',').unwrap().1)
            .collect::<Vec<_>>()
            .join("\n");
        let g = read_pss(no_weight.as_bytes(), &|c| c == "50007", &|_| true, "x").unwrap();
        assert_eq!(g.schools.len(), 2);
        assert!(g.response.is_empty());
    }

    #[test]
    fn ipeds_year_choice_skips_years_with_no_cached_answer() {
        // The clock says 2027; the cache was filled in 2026.
        let c = choose_ipeds_year(&[2027, 2026, 2025, 2024, 2023], |y, _| {
            Ok(match y {
                2027 => None,
                2026 | 2025 => Some(false),
                _ => Some(true),
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(
            c,
            IpedsYearChoice {
                year: 2024,
                not_published: vec![2026, 2025],
                not_known_offline: vec![2027],
            }
        );
        // One missing file of the three rules a year out, and the rest of
        // that year's files are not asked about.
        let mut asked = Vec::new();
        let c = choose_ipeds_year(&[2025, 2024], |y, stem| {
            asked.push(stem.to_string());
            Ok(Some(!(y == 2025 && stem == "EF2025A_DIST")))
        })
        .unwrap()
        .unwrap();
        assert_eq!(c.year, 2024);
        assert_eq!(
            asked,
            [
                "EF2025A",
                "EF2025A_DIST",
                "EF2024A",
                "EF2024A_DIST",
                "HD2024"
            ]
        );
        // No year with all three files, and a failed probe.
        assert_eq!(choose_ipeds_year(&[2027], |_, _| Ok(None)).unwrap(), None);
        assert_eq!(
            choose_ipeds_year(&[2027, 2026], |_, _| Ok(Some(false))).unwrap(),
            None
        );
        assert!(choose_ipeds_year(&[2027], |_, _| Err(DataError::Invalid("x".into()))).is_err());
    }

    /// An offline session whose cache was filled in an earlier calendar year
    /// settles on the newest year the cache knows. Before this was fixed it
    /// stopped at "whether IPEDS EF<this year>A exists".
    #[test]
    fn offline_colleges_use_the_newest_year_the_cache_knows() {
        let dir = crate::session::tests::temp_dir("ipeds-offline");
        let script = crate::fetch::tests::Script::new(vec![]);
        let mut s = crate::session::tests::session(&script, &dir, NetworkMode::Offline);
        let this_year: u16 = utc::now_rfc3339()[..4].parse().unwrap();
        let known = this_year - 1;
        for stem in [
            format!("EF{known}A"),
            format!("EF{known}A_DIST"),
            format!("HD{known}"),
        ] {
            let url = format!("{IPEDS_FILES}{stem}.zip");
            let mut p = s.cache.index_path(&url).into_os_string();
            p.push(".probe.json");
            let rec = ProbeRecord {
                url,
                exists: true,
                retrieved_unix: 0,
                retrieved_utc: "1970-01-01T00:00:00Z".into(),
            };
            write_atomic(
                std::path::Path::new(&p),
                serde_json::to_string(&rec).unwrap().as_bytes(),
            )
            .unwrap();
        }
        let r = Region::new("T", [crate::region::CountyFips::new("50", "007").unwrap()]).unwrap();
        let e = s.colleges(&r, YearChoice::Latest).unwrap_err().to_string();
        // The year is settled; what the cache lacks is that year's data
        // files, not an answer about the clock's year.
        assert!(e.contains(&format!("HD{known}.zip")), "{e}");
        assert!(!e.contains(&format!("EF{this_year}A")), "{e}");
        assert_eq!(s.stats().requests, 0);
        // A year the caller names and the cache cannot answer for is still
        // reported as missing from the cache.
        let e = s
            .colleges(&r, YearChoice::Year(this_year))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains(&format!("whether IPEDS EF{this_year}A exists")),
            "{e}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn private_schools_need_the_agreement() {
        let dir = crate::session::tests::temp_dir("pss-dua");
        let script = crate::fetch::tests::Script::new(vec![]);
        let mut s = crate::session::tests::session(&script, &dir, NetworkMode::Online);
        let r = Region::new("T", [crate::region::CountyFips::new("50", "007").unwrap()]).unwrap();
        let e = s
            .private_schools(&r, SchoolOptions::default())
            .unwrap_err()
            .to_string();
        assert!(e.contains("statistical purposes"), "{e}");
        assert_eq!(s.stats().requests, 0);
        std::fs::remove_dir_all(&dir).ok();
    }
}

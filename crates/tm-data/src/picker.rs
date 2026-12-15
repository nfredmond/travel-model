//! Data for a region picker. A region is always a set of whole counties
//! ([`crate::Region`]); this module supplies what a planner needs to choose
//! one:
//!
//! - county outlines for a map and for overlap tests, from the Census
//!   cartographic boundary files (`cb_<year>_us_county_<scale>.zip`), and
//!   state outlines for the map;
//! - county population, from the Census Bureau's annual county population
//!   estimates (`co-est<year>-alldata.csv`);
//! - Metropolitan Planning Organization boundaries, from the Bureau of
//!   Transportation Statistics' National Transportation Atlas Database
//!   (NTAD), generalized by the server to about 100 m;
//! - places (cities, towns, census designated places), from the Census
//!   Gazetteer places file, with the counties each place touched in the 2020
//!   Census place-by-county list, and the population of incorporated places
//!   from the Census Bureau's annual city and town estimates
//!   (`sub-est<year>.csv`), used to put the largest match first in a search.
//!
//! Choosing an MPO or a place gives a list of counties, never a partial
//! county: [`PickerData::counties_for_mpo`] and
//! [`PickerData::counties_for_place`] say how each county was found.
//!
//! The Island Areas (American Samoa, Guam, the Northern Mariana Islands, and
//! the U.S. Virgin Islands) are left out, because the county list and most
//! data sources do not cover them; [`ISLAND_AREAS_NOTE`] says so in plain
//! words for a screen.
//!
//! Every file is fetched through the session, so it is cached, works
//! offline once cached, and is recorded in the provenance ledger.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use serde::{Deserialize, Serialize};
use shapefile::dbase::{self, FieldValue};

use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta, Ledger};
use crate::region::{CountyList, LonLat, STATES};
use crate::session::{DataSession, FileSpec};
use crate::vintage::{VintageChoice, YearChoice};

const TIGER_ROOT: &str = "https://www2.census.gov/geo/tiger/";
const GAZ_ROOT: &str = "https://www2.census.gov/geo/docs/maps-data/data/gazetteer/";
const POPEST_ROOT: &str = "https://www2.census.gov/programs-surveys/popest/datasets/";
/// The 2020 Census place-by-county reference file. It is a fixed product of
/// the 2020 Census, not an annual release, so its name is not discovered.
pub const PLACE_BY_COUNTY_2020_URL: &str =
    "https://www2.census.gov/geo/docs/reference/codes2020/national_place_by_county2020.txt";
/// The NTAD MPO boundary feature service (BTS, hosted on ArcGIS Online).
pub const NTAD_MPO_SERVICE: &str = "https://services.arcgis.com/xOi1kZaI0eWDREZv/ArcGIS/rest/services/NTAD_Metropolitan_Planning_Organizations/FeatureServer";
/// Simplification the MPO query asks the server for, in degrees (about
/// 100 m at mid-latitudes).
pub const MPO_SIMPLIFY_DEG: f64 = 0.001;
pub const BTS_PUBLISHER: &str =
    "U.S. Department of Transportation, Bureau of Transportation Statistics (NTAD)";
/// A county is pre-checked in an MPO's list when at least this share of its
/// area lies inside the MPO boundary. A smaller share can be a real part of
/// the MPO or an edge where the two boundary files differ, so those counties
/// are listed with their share and area and left for the planner to decide.
/// When no county reaches the threshold, the county with the largest share
/// is pre-checked.
pub const MPO_MIN_SHARE: f64 = 0.02;
/// An MPO overlap smaller than both of these is a trace along a shared
/// line and is not listed at all.
const MPO_TRACE_SQ_MI: f64 = 0.25;
const MPO_TRACE_SHARE: f64 = 0.005;
/// Latitude rows used to integrate the overlap of two areas. Within a row
/// that holds no vertex and no crossing of the two boundaries the midpoint
/// rule is exact, so the error is far below one hundredth of a percentage
/// point of a county's area (checked against exact polygon overlaps; see the
/// tests).
const OVERLAP_ROWS: usize = 4096;
/// Mean Earth radius in meters (IUGG), for areas on the sphere.
const EARTH_RADIUS_M: f64 = 6_371_008.8;
const SQ_M_PER_SQ_MI: f64 = 2_589_988.110336;
/// A center point that falls in no county outline (in water, or on a shore
/// the outline file clips) is given to the nearest outline within this
/// distance.
const NEAREST_OUTLINE_MAX_M: f64 = 5_000.0;

/// Why the Island Areas cannot be chosen, for a search result or a map note.
pub const ISLAND_AREAS_NOTE: &str = "American Samoa, Guam, the Northern Mariana Islands, and the U.S. \
     Virgin Islands cannot be chosen: the Census county list, LEHD jobs data, and most other files this app \
     reads do not cover them.";

/// What a search for a retired Connecticut county code is told.
pub const CONNECTICUT_CODES_NOTE: &str = "Connecticut's eight counties (codes 09001 to 09015) were replaced \
     by nine planning regions (codes 09110 to 09190) in 2022. Search for the planning region or a town.";

/// Scale of a cartographic boundary file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CbScale {
    /// 1:500,000
    K500,
    /// 1:5,000,000
    M5,
    /// 1:20,000,000
    M20,
}

impl CbScale {
    fn tag(self) -> &'static str {
        match self {
            CbScale::K500 => "500k",
            CbScale::M5 => "5m",
            CbScale::M20 => "20m",
        }
    }
    fn describe(self) -> &'static str {
        match self {
            CbScale::K500 => "1:500,000",
            CbScale::M5 => "1:5,000,000",
            CbScale::M20 => "1:20,000,000",
        }
    }
}

/// A named area with polygons. Each polygon is a list of rings; the first
/// ring is the outer boundary and any others are holes. Coordinates are
/// longitude and latitude in degrees as published (NAD83 for Census files,
/// WGS84 for the NTAD service).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub id: String,
    pub name: String,
    pub polygons: Vec<Vec<Vec<LonLat>>>,
    /// `[min_lon, min_lat, max_lon, max_lat]`
    pub bbox: [f64; 4],
}

impl Area {
    pub fn new(id: String, name: String, polygons: Vec<Vec<Vec<LonLat>>>) -> Self {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for p in polygons.iter().flatten().flatten() {
            b[0] = b[0].min(p.lon);
            b[1] = b[1].min(p.lat);
            b[2] = b[2].max(p.lon);
            b[3] = b[3].max(p.lat);
        }
        Self {
            id,
            name,
            polygons,
            bbox: b,
        }
    }

    pub fn bbox_intersects(&self, o: &Area) -> bool {
        self.bbox[0] <= o.bbox[2]
            && o.bbox[0] <= self.bbox[2]
            && self.bbox[1] <= o.bbox[3]
            && o.bbox[1] <= self.bbox[3]
    }

    /// Even-odd point-in-polygon test over every ring.
    pub fn contains(&self, p: LonLat) -> bool {
        if p.lon < self.bbox[0]
            || p.lon > self.bbox[2]
            || p.lat < self.bbox[1]
            || p.lat > self.bbox[3]
        {
            return false;
        }
        let mut inside = false;
        for ring in self.polygons.iter().flatten() {
            let n = ring.len();
            if n < 3 {
                continue;
            }
            let mut j = n - 1;
            for i in 0..n {
                let (a, b) = (ring[i], ring[j]);
                if (a.lat > p.lat) != (b.lat > p.lat)
                    && p.lon < (b.lon - a.lon) * (p.lat - a.lat) / (b.lat - a.lat) + a.lon
                {
                    inside = !inside;
                }
                j = i;
            }
        }
        inside
    }

    /// For each of `n` latitude rows starting at `lat0` with height `dlat`,
    /// the sorted longitudes where this area's rings cross the row's middle
    /// latitude. Pairs of crossings bound the part of the row inside the
    /// area (even-odd rule, so holes and multi-part areas are handled).
    fn row_crossings(&self, lat0: f64, dlat: f64, n: usize) -> Vec<Vec<f64>> {
        let mut rows: Vec<Vec<f64>> = vec![Vec::new(); n];
        for ring in self.polygons.iter().flatten() {
            let m = ring.len();
            if m < 3 {
                continue;
            }
            let mut j = m - 1;
            for i in 0..m {
                let (a, b) = (ring[j], ring[i]);
                j = i;
                if a.lat == b.lat {
                    continue;
                }
                let (lo, hi) = if a.lat < b.lat { (a, b) } else { (b, a) };
                // Rows whose middle latitude y has lo.lat <= y < hi.lat: the
                // same half-open rule as `contains`, so a vertex shared by
                // two edges is counted once.
                let first = ((lo.lat - lat0) / dlat - 0.5).ceil().max(0.0);
                let end = ((hi.lat - lat0) / dlat - 0.5).ceil().min(n as f64);
                if end <= first {
                    continue;
                }
                let slope = (hi.lon - lo.lon) / (hi.lat - lo.lat);
                for (k, row) in rows
                    .iter_mut()
                    .enumerate()
                    .take(end as usize)
                    .skip(first as usize)
                {
                    let y = lat0 + (k as f64 + 0.5) * dlat;
                    row.push(lo.lon + (y - lo.lat) * slope);
                }
            }
        }
        for r in &mut rows {
            r.sort_by(f64::total_cmp);
        }
        rows
    }

    /// This area's size and the size of the part of it inside `other`, in
    /// square meters on the sphere.
    ///
    /// Both areas are cut into [`OVERLAP_ROWS`] latitude rows over this
    /// area's height. In each row the stretches of longitude inside each
    /// area are found exactly from the ring edges, the stretches the two
    /// share are measured, and each row is weighted by the cosine of its
    /// latitude, so the result is an area, not a count of degrees.
    pub fn overlap_with(&self, other: &Area) -> Overlap {
        let height = self.bbox[3] - self.bbox[1];
        if height.is_nan() || height <= 0.0 || !height.is_finite() {
            return Overlap::default();
        }
        let n = OVERLAP_ROWS;
        let dlat = height / n as f64;
        let mine = self.row_crossings(self.bbox[1], dlat, n);
        let theirs = if self.bbox_intersects(other) {
            other.row_crossings(self.bbox[1], dlat, n)
        } else {
            vec![Vec::new(); n]
        };
        // Sum in row order, south to north, so the result does not depend on
        // anything but the two areas.
        let (mut own, mut both) = (0.0f64, 0.0f64);
        for k in 0..n {
            let a = &mine[k];
            if a.len() < 2 {
                continue;
            }
            let w = libm::cos((self.bbox[1] + (k as f64 + 0.5) * dlat).to_radians());
            let mut own_deg = 0.0;
            for p in a.as_chunks::<2>().0 {
                own_deg += p[1] - p[0];
            }
            own += w * own_deg;
            let b = &theirs[k];
            if b.len() < 2 {
                continue;
            }
            // Length shared by two sorted lists of stretches.
            let (mut i, mut j, mut shared) = (0, 0, 0.0);
            while i + 1 < a.len() && j + 1 < b.len() {
                let lo = a[i].max(b[j]);
                let hi = a[i + 1].min(b[j + 1]);
                if hi > lo {
                    shared += hi - lo;
                }
                if a[i + 1] < b[j + 1] {
                    i += 2;
                } else {
                    j += 2;
                }
            }
            both += w * shared;
        }
        // Degrees of longitude times degrees of latitude, to square meters.
        let k = EARTH_RADIUS_M * EARTH_RADIUS_M * dlat.to_radians() * 1f64.to_radians();
        Overlap {
            area_m2: own * k,
            shared_m2: both * k,
        }
    }

    /// Distance in meters from a point to the nearest ring edge of this
    /// area (0 when the point is inside), on a local flat approximation that
    /// is good to well under 1 percent at these distances.
    pub fn distance_m(&self, p: LonLat) -> f64 {
        if self.contains(p) {
            return 0.0;
        }
        let m_per_deg = EARTH_RADIUS_M * 1f64.to_radians();
        let kx = m_per_deg * libm::cos(p.lat.to_radians());
        let mut best = f64::INFINITY;
        for ring in self.polygons.iter().flatten() {
            let n = ring.len();
            if n < 2 {
                continue;
            }
            let mut j = n - 1;
            for i in 0..n {
                let (ax, ay) = (
                    (ring[j].lon - p.lon) * kx,
                    (ring[j].lat - p.lat) * m_per_deg,
                );
                let (bx, by) = (
                    (ring[i].lon - p.lon) * kx,
                    (ring[i].lat - p.lat) * m_per_deg,
                );
                j = i;
                let (dx, dy) = (bx - ax, by - ay);
                let len2 = dx * dx + dy * dy;
                let t = if len2 > 0.0 {
                    (-(ax * dx + ay * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let (cx, cy) = (ax + t * dx, ay + t * dy);
                best = best.min((cx * cx + cy * cy).sqrt());
            }
        }
        best
    }
}

/// The result of [`Area::overlap_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Overlap {
    /// Size of the first area, square meters.
    pub area_m2: f64,
    /// Size of the part of it inside the second area, square meters.
    pub shared_m2: f64,
}

impl Overlap {
    /// The shared part as a share of the first area, or `None` when the
    /// first area has no size.
    pub fn share(&self) -> Option<f64> {
        (self.area_m2 > 0.0).then(|| (self.shared_m2 / self.area_m2).clamp(0.0, 1.0))
    }
}

/// Cartographic boundary outlines for one layer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outlines {
    pub year: u16,
    pub scale: CbScale,
    /// Sorted by GEOID.
    pub areas: Vec<Area>,
}

/// County population estimates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PopulationTable {
    /// The estimate year (population on July 1 of this year).
    pub year: u16,
    /// Five-digit county GEOID to population.
    pub by_county: BTreeMap<String, i64>,
}

/// One MPO.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mpo {
    /// NTAD `MPO_ID`.
    pub id: String,
    pub name: String,
    /// NTAD `STATE`: the USPS code of the MPO's principal state.
    pub state: String,
    pub area: Area,
}

/// The national MPO boundary set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MpoSet {
    /// The date the dataset was compiled, as BTS states it, `YYYY-MM-DD`.
    pub compiled: String,
    /// Sorted by name.
    pub mpos: Vec<Mpo>,
}

/// One place from the Gazetteer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// Seven-digit place GEOID.
    pub geoid: String,
    pub usps: String,
    pub name: String,
    pub land_area_m2: i64,
    pub internal_point: LonLat,
}

/// The national places list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaceSet {
    pub year: u16,
    /// Sorted by GEOID.
    pub places: Vec<Place>,
    /// From the 2020 Census place-by-county list: place GEOID to the county
    /// GEOIDs it touched in 2020. Empty when that file could not be read.
    pub counties_2020: BTreeMap<String, Vec<String>>,
}

/// Population of incorporated places from the Census Bureau's annual city
/// and town estimates. Census designated places have no annual estimate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacePopulation {
    /// The estimate year (population on July 1 of this year).
    pub year: u16,
    /// Seven-digit place GEOID to population.
    pub by_place: BTreeMap<String, i64>,
}

/// Everything a region picker needs. Only the county list is required; any
/// other source that could not be read is `None` and explained in
/// `problems`.
#[derive(Clone, Debug)]
pub struct PickerData {
    pub counties: CountyList,
    /// Outlines used for overlap tests and place lookups (1:500,000).
    pub county_outlines: Option<Outlines>,
    /// Outlines drawn on the map.
    pub map_counties: Option<Outlines>,
    pub map_states: Option<Outlines>,
    pub population: Option<PopulationTable>,
    pub mpos: Option<MpoSet>,
    pub places: Option<PlaceSet>,
    /// Used only to order search results.
    pub place_population: Option<PlacePopulation>,
    /// Plain-language reasons an optional source is missing.
    pub problems: Vec<String>,
    /// Provenance of every file read.
    pub ledger: Ledger,
}

/// What a search found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitKind {
    County,
    Mpo,
    Place,
}

/// One search result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub kind: HitKind,
    /// County or place GEOID, or NTAD MPO ID.
    pub id: String,
    /// The name with its state, and with its county when two places in one
    /// state share a name.
    pub label: String,
    /// County or incorporated-place population from the estimates named in
    /// [`PickerData`], when there is one. It orders the results.
    pub population: Option<i64>,
}

/// What a search found: the first results of each kind, how many matched in
/// all, and anything the planner should be told.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPage {
    /// Up to the asked-for number of each kind: counties, then MPOs, then
    /// places, each with the largest population first.
    pub hits: Vec<SearchHit>,
    /// Every match of each kind, including those not in `hits`.
    pub county_matches: usize,
    pub mpo_matches: usize,
    pub place_matches: usize,
    /// Set when the search names something that cannot be chosen (an
    /// Island Area, a retired Connecticut county code).
    pub note: Option<String>,
}

/// One county an MPO or place selects, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CountyMatch {
    pub geoid: String,
    /// Share of the county's area inside the MPO boundary (MPOs only).
    pub share: Option<f64>,
    /// Area of the county inside the MPO boundary, square meters (MPOs
    /// only).
    pub overlap_m2: Option<f64>,
    /// How the county was found, in plain language.
    pub reason: String,
}

/// The counties an MPO or place selects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Expansion {
    /// Counties offered pre-checked.
    pub counties: Vec<CountyMatch>,
    /// Counties not pre-checked, with the reason: an MPO overlap below the
    /// threshold (the planner may still add it), or a retired county code
    /// (which cannot be added).
    pub left_out: Vec<CountyMatch>,
    /// How the list was made, for display.
    pub method: String,
}

// ---------------------------------------------------------------- parsing

fn text_field(rec: &dbase::Record, name: &str) -> String {
    match rec.get(name) {
        Some(FieldValue::Character(Some(s))) => s.trim().to_string(),
        _ => String::new(),
    }
}

/// Reads every polygon in a cartographic boundary zip. `name_fields` are
/// tried in order for the display name.
pub fn read_cb_zip(bytes: &[u8], file: &str, name_fields: &[&str]) -> Result<Vec<Area>> {
    let perr = |e: &dyn std::fmt::Display| DataError::parse(file, e.to_string());
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| perr(&e))?;
    let mut member = |ext: &str| -> Result<Vec<u8>> {
        let name = crate::archive::find_member(&zip, ext)
            .ok_or_else(|| DataError::parse(file, format!("no {ext} file inside")))?;
        let mut v = Vec::new();
        zip.by_name(&name)
            .map_err(|e| perr(&e))?
            .read_to_end(&mut v)
            .map_err(|e| perr(&e))?;
        Ok(v)
    };
    let shp = member(".shp")?;
    let dbf = member(".dbf")?;
    let mut dbr = dbase::Reader::new(Cursor::new(dbf)).map_err(|e| perr(&e))?;
    let records = dbr.read().map_err(|e| perr(&e))?;
    let sr = shapefile::ShapeReader::new(Cursor::new(shp)).map_err(|e| perr(&e))?;
    let shapes = sr.read_as::<shapefile::Polygon>().map_err(|e| perr(&e))?;
    if shapes.len() != records.len() {
        return Err(DataError::parse(
            file,
            format!(
                "{} shapes but {} attribute records",
                shapes.len(),
                records.len()
            ),
        ));
    }
    let mut out = Vec::with_capacity(shapes.len());
    for (poly, rec) in shapes.iter().zip(&records) {
        let geoid = text_field(rec, "GEOID");
        if geoid.is_empty() {
            return Err(DataError::parse(file, "a record has no GEOID"));
        }
        let name = name_fields
            .iter()
            .map(|f| text_field(rec, f))
            .find(|n| !n.is_empty())
            .unwrap_or_default();
        let mut polygons: Vec<Vec<Vec<LonLat>>> = Vec::new();
        for ring in poly.rings() {
            let pts: Vec<LonLat> = ring
                .points()
                .iter()
                .map(|p| LonLat { lon: p.x, lat: p.y })
                .collect();
            match ring {
                shapefile::PolygonRing::Outer(_) => polygons.push(vec![pts]),
                shapefile::PolygonRing::Inner(_) => match polygons.last_mut() {
                    Some(p) => p.push(pts),
                    None => polygons.push(vec![pts]),
                },
            }
        }
        out.push(Area::new(geoid, name, polygons));
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Parses `co-est<year>-alldata.csv`: county rows (`SUMLEV` 050) and the
/// `POPESTIMATE<year>` column for `year`.
pub fn parse_popest_counties(text: &str, year: u16) -> Result<BTreeMap<String, i64>> {
    let file = format!("co-est{year}-alldata.csv");
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DataError::parse(&file, "the file is empty"))?;
    let cols: Vec<&str> = header.split(',').map(str::trim).collect();
    let idx = |n: &str| {
        cols.iter()
            .position(|c| *c == n)
            .ok_or_else(|| DataError::parse(&file, format!("no {n} column")))
    };
    let pop_col = format!("POPESTIMATE{year}");
    let (i_sum, i_st, i_co, i_pop) = (
        idx("SUMLEV")?,
        idx("STATE")?,
        idx("COUNTY")?,
        idx(&pop_col)?,
    );
    let mut out = BTreeMap::new();
    for (n, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(',').collect();
        let get = |i: usize| {
            f.get(i)
                .map(|s| s.trim())
                .ok_or_else(|| DataError::parse(&file, format!("line {} is short", n + 2)))
        };
        if get(i_sum)? != "050" {
            continue;
        }
        let geoid = format!("{:0>2}{:0>3}", get(i_st)?, get(i_co)?);
        let pop: i64 = get(i_pop)?
            .parse()
            .map_err(|_| DataError::parse(&file, format!("line {}: bad {pop_col}", n + 2)))?;
        out.insert(geoid, pop);
    }
    if out.is_empty() {
        return Err(DataError::parse(&file, "no county rows (SUMLEV 050)"));
    }
    Ok(out)
}

/// Parses `sub-est<year>.csv`: incorporated places (`SUMLEV` 162) and the
/// `POPESTIMATE<year>` column for `year`, keyed by seven-digit place GEOID.
/// The file is read as bytes because place names in it are not always
/// UTF-8; only the code and number columns are used.
pub fn parse_place_population(bytes: &[u8], year: u16) -> Result<BTreeMap<String, i64>> {
    let file = format!("sub-est{year}.csv");
    let perr = |m: String| DataError::parse(&file, m);
    let mut rdr = csv::ReaderBuilder::new().flexible(true).from_reader(bytes);
    let headers = rdr.byte_headers().map_err(|e| perr(e.to_string()))?.clone();
    let idx = |n: &str| {
        headers
            .iter()
            .position(|h| h.trim_ascii() == n.as_bytes())
            .ok_or_else(|| perr(format!("no {n} column")))
    };
    let pop_col = format!("POPESTIMATE{year}");
    let (i_sum, i_st, i_pl, i_pop) = (idx("SUMLEV")?, idx("STATE")?, idx("PLACE")?, idx(&pop_col)?);
    let mut out = BTreeMap::new();
    for (n, rec) in rdr.byte_records().enumerate() {
        let rec = rec.map_err(|e| perr(format!("line {}: {e}", n + 2)))?;
        let field = |i: usize| rec.get(i).map(|f| f.trim_ascii()).unwrap_or(b"");
        if field(i_sum) != b"162" {
            continue;
        }
        let text = |i: usize| std::str::from_utf8(field(i)).unwrap_or("");
        let (st, pl) = (text(i_st), text(i_pl));
        if st.len() > 2
            || pl.len() > 5
            || !(st.bytes().chain(pl.bytes())).all(|b| b.is_ascii_digit())
        {
            return Err(perr(format!("line {}: bad STATE or PLACE code", n + 2)));
        }
        let pop: i64 = text(i_pop)
            .parse()
            .map_err(|_| perr(format!("line {}: bad {pop_col}", n + 2)))?;
        out.insert(format!("{st:0>2}{pl:0>5}"), pop);
    }
    if out.is_empty() {
        return Err(perr("no incorporated place rows (SUMLEV 162)".into()));
    }
    Ok(out)
}

/// Parses a Gazetteer places file (pipe- or tab-delimited).
pub fn parse_gazetteer_places(text: &str) -> Result<Vec<Place>> {
    let file = "Gazetteer places file";
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DataError::parse(file, "the file is empty"))?;
    let delim = if header.contains('|') { '|' } else { '\t' };
    let cols: Vec<String> = header.split(delim).map(|c| c.trim().to_string()).collect();
    let idx = |name: &str| {
        cols.iter()
            .position(|c| c == name)
            .ok_or_else(|| DataError::parse(file, format!("no {name} column")))
    };
    let (i_usps, i_geoid, i_name, i_aland) =
        (idx("USPS")?, idx("GEOID")?, idx("NAME")?, idx("ALAND")?);
    let (i_lat, i_lon) = (idx("INTPTLAT")?, idx("INTPTLONG")?);
    let mut out = Vec::new();
    for (n, line) in lines.enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(delim).map(str::trim).collect();
        let get = |i: usize| {
            f.get(i)
                .copied()
                .ok_or_else(|| DataError::parse(file, format!("line {} is short", n + 2)))
        };
        let bad = |what: &str| DataError::parse(file, format!("line {}: bad {what}", n + 2));
        let geoid = get(i_geoid)?;
        if geoid.len() != 7 || !geoid.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("GEOID"));
        }
        out.push(Place {
            geoid: geoid.to_string(),
            usps: get(i_usps)?.to_string(),
            name: get(i_name)?.to_string(),
            land_area_m2: get(i_aland)?.parse().map_err(|_| bad("ALAND"))?,
            internal_point: LonLat {
                lon: get(i_lon)?.parse().map_err(|_| bad("INTPTLONG"))?,
                lat: get(i_lat)?.parse().map_err(|_| bad("INTPTLAT"))?,
            },
        });
    }
    out.sort_by(|a, b| a.geoid.cmp(&b.geoid));
    Ok(out)
}

/// Parses the 2020 place-by-county list into place GEOID to county GEOIDs.
pub fn parse_place_by_county(text: &str) -> Result<BTreeMap<String, Vec<String>>> {
    let file = "national_place_by_county2020.txt";
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DataError::parse(file, "the file is empty"))?;
    let cols: Vec<&str> = header.split('|').map(str::trim).collect();
    let idx = |n: &str| {
        cols.iter()
            .position(|c| *c == n)
            .ok_or_else(|| DataError::parse(file, format!("no {n} column")))
    };
    let (i_st, i_co, i_pl) = (idx("STATEFP")?, idx("COUNTYFP")?, idx("PLACEFP")?);
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in lines {
        let f: Vec<&str> = line.split('|').map(str::trim).collect();
        let (Some(st), Some(co), Some(pl)) = (f.get(i_st), f.get(i_co), f.get(i_pl)) else {
            continue;
        };
        if st.len() != 2 || co.len() != 3 || pl.len() != 5 {
            continue;
        }
        let v = out.entry(format!("{st}{pl}")).or_default();
        let c = format!("{st}{co}");
        if !v.contains(&c) {
            v.push(c);
        }
    }
    for v in out.values_mut() {
        v.sort();
    }
    Ok(out)
}

/// Finds "compiled on <Month> <day>, <year>" in an NTAD service description
/// and returns `YYYY-MM-DD`.
pub fn parse_compiled_date(description: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let lower = description.to_ascii_lowercase();
    let at = lower.find("compiled on ")? + "compiled on ".len();
    let rest: Vec<&str> = lower[at..].split_whitespace().take(3).collect();
    if rest.len() < 3 {
        return None;
    }
    let m = MONTHS.iter().position(|m| *m == rest[0])? + 1;
    let d: u32 = rest[1].trim_end_matches(',').parse().ok()?;
    let y: u32 = rest[2]
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .ok()?;
    ((1..=31).contains(&d) && (1990..=2200).contains(&y)).then(|| format!("{y:04}-{m:02}-{d:02}"))
}

/// The date part of an RFC 3339 time. A damaged record that is shorter, or
/// that has no character boundary there, is returned whole instead of
/// panicking.
fn retrieval_day(utc: &str) -> &str {
    utc.get(..10).unwrap_or(utc)
}

fn json_ring(v: &serde_json::Value) -> Option<Vec<LonLat>> {
    v.as_array()?
        .iter()
        .map(|p| {
            let a = p.as_array()?;
            Some(LonLat {
                lon: a.first()?.as_f64()?,
                lat: a.get(1)?.as_f64()?,
            })
        })
        .collect()
}

/// Parses the NTAD MPO GeoJSON the feature service returns.
pub fn parse_mpo_geojson(text: &str, compiled: &str) -> Result<MpoSet> {
    let file = "NTAD MPO boundaries (GeoJSON)";
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| DataError::parse(file, e.to_string()))?;
    let truncated = v
        .get("exceededTransferLimit")
        .or_else(|| {
            v.get("properties")
                .and_then(|p| p.get("exceededTransferLimit"))
        })
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    if truncated {
        return Err(DataError::parse(
            file,
            "the server returned only part of the MPO list (exceededTransferLimit)",
        ));
    }
    let feats = v
        .get("features")
        .and_then(|f| f.as_array())
        .ok_or_else(|| DataError::parse(file, "no features array"))?;
    let mut mpos = Vec::new();
    for f in feats {
        let p = &f["properties"];
        let s = |k: &str| {
            p.get(k)
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let (id, name, state) = (s("MPO_ID"), s("MPO_NAME"), s("STATE"));
        if id.is_empty() || name.is_empty() {
            return Err(DataError::parse(
                file,
                "a feature has no MPO_ID or MPO_NAME",
            ));
        }
        let g = &f["geometry"];
        let polygons: Vec<Vec<Vec<LonLat>>> = match g.get("type").and_then(|t| t.as_str()) {
            Some("Polygon") => vec![
                g["coordinates"]
                    .as_array()
                    .ok_or_else(|| DataError::parse(file, format!("{name}: bad coordinates")))?
                    .iter()
                    .map(json_ring)
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| DataError::parse(file, format!("{name}: bad ring")))?,
            ],
            Some("MultiPolygon") => g["coordinates"]
                .as_array()
                .ok_or_else(|| DataError::parse(file, format!("{name}: bad coordinates")))?
                .iter()
                .map(|poly| {
                    poly.as_array()?
                        .iter()
                        .map(json_ring)
                        .collect::<Option<Vec<_>>>()
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| DataError::parse(file, format!("{name}: bad ring")))?,
            _ => {
                return Err(DataError::parse(
                    file,
                    format!("{name}: geometry is not a polygon"),
                ));
            }
        };
        mpos.push(Mpo {
            area: Area::new(id.clone(), name.clone(), polygons),
            id,
            name,
            state,
        });
    }
    if mpos.is_empty() {
        return Err(DataError::parse(file, "the MPO list is empty"));
    }
    mpos.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Ok(MpoSet {
        compiled: compiled.to_string(),
        mpos,
    })
}

// ---------------------------------------------------------------- fetching

fn census_meta(title: String, attribution: String, vintage: String, method: String) -> DatasetMeta {
    DatasetMeta {
        title,
        publisher: CENSUS_PUBLISHER.into(),
        license: CENSUS_TERMS.into(),
        attribution,
        vintage,
        vintage_method: method,
    }
}

impl DataSession {
    fn read_cached(&mut self, spec: FileSpec) -> Result<Vec<u8>> {
        let files = self.ensure_files(&[spec])?;
        std::fs::read(&files[0].path).map_err(|e| DataError::io(&files[0].path, &e))
    }

    /// The newest cartographic boundary year that has the national file for
    /// `layer` at `scale`.
    fn cb_year(&mut self, layer: &str, scale: CbScale, year: YearChoice) -> Result<VintageChoice> {
        self.discover_year(
            year,
            &format!("a national cartographic boundary file of {layer} outlines"),
            TIGER_ROOT,
            "GENZ",
            "/",
            |s, y| {
                let url = format!("{TIGER_ROOT}GENZ{y}/shp/");
                let l = match s.index_text(&url, "cartographic boundary file listing", Expect::Html)
                {
                    Ok(l) => l,
                    Err(DataError::Http { status: 404, .. }) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let want = format!("cb_{y}_us_{layer}_{}.zip", scale.tag());
                Ok(l.names()
                    .contains(&want)
                    .then(|| format!("{want} is listed at {}", l.describe())))
            },
        )
    }

    /// National county or state outlines from the Census cartographic
    /// boundary files. `layer` is `county` or `state`.
    pub fn cb_outlines(
        &mut self,
        layer: &str,
        scale: CbScale,
        year: YearChoice,
    ) -> Result<Outlines> {
        if !matches!(layer, "county" | "state") {
            return Err(DataError::Invalid(format!(
                "{layer:?} is not a supported outline layer (county or state)"
            )));
        }
        let choice = self.cb_year(layer, scale, year)?;
        let y = choice.year;
        let file_name = format!("cb_{y}_us_{layer}_{}.zip", scale.tag());
        let plural = if layer == "county" {
            "counties"
        } else {
            "states"
        };
        let spec = FileSpec {
            dataset_id: format!("census-cb-{layer}-{}", scale.tag()),
            file_name: file_name.clone(),
            url: format!("{TIGER_ROOT}GENZ{y}/shp/{file_name}"),
            with_key: false,
            expect: Expect::Data,
            label: format!("{y} {plural} outlines (Census cartographic boundary file)"),
            meta: census_meta(
                format!(
                    "{y} Cartographic Boundary File, {plural} ({}), national",
                    scale.describe()
                ),
                format!("Source: U.S. Census Bureau, {y} Cartographic Boundary Files."),
                y.to_string(),
                choice.method,
            ),
            checksum: None,
        };
        let bytes = self.read_cached(spec)?;
        let names: &[&str] = if layer == "county" {
            &["NAMELSAD", "NAME"]
        } else {
            &["NAME"]
        };
        // The national files also cover the Island Areas (American Samoa,
        // Guam, the Northern Mariana Islands, the U.S. Virgin Islands),
        // which the county list and the data sources do not.
        let mut areas = read_cb_zip(&bytes, &file_name, names)?;
        areas.retain(|a| STATES.iter().any(|s| a.id.get(..2) == Some(s.0)));
        Ok(Outlines {
            year: y,
            scale,
            areas,
        })
    }

    /// The newest population estimates folder that has the file `name_of`
    /// gives for its end year, under `sub_dir` (for example
    /// `counties/totals/`). Returns the year, the file's URL and name, and
    /// how the year was chosen.
    fn popest_newest(
        &mut self,
        sub_dir: &str,
        what: &str,
        name_of: &dyn Fn(u16) -> String,
    ) -> Result<(u16, String, String, String)> {
        let root = self.index_text(
            POPEST_ROOT,
            "directory listing of Census population estimates",
            Expect::Html,
        )?;
        // Folders are named by span, for example `2020-2025/`.
        let mut spans: Vec<(u16, u16, String)> = root
            .names()
            .into_iter()
            .filter_map(|n| {
                let s = n.strip_suffix('/')?;
                let (a, b) = s.split_once('-')?;
                if a.len() != 4 || b.len() != 4 {
                    return None;
                }
                Some((a.parse().ok()?, b.parse().ok()?, n.clone()))
            })
            .collect();
        spans.sort_by_key(|s| std::cmp::Reverse((s.1, s.0)));
        let newest = spans.first().map(|s| s.1);
        for (_, end, folder) in &spans {
            let url = format!("{POPEST_ROOT}{folder}{sub_dir}");
            let l = match self.index_text(&url, &format!("{what} listing"), Expect::Html) {
                Ok(l) => l,
                Err(DataError::Http { status: 404, .. }) => continue,
                Err(e) => return Err(e),
            };
            let file_name = name_of(*end);
            if !l.names().contains(&file_name) {
                continue;
            }
            let mut method = format!(
                "newest estimates folder listed at {} that has {file_name}; {file_name} is listed at {}",
                root.describe(),
                l.describe()
            );
            if Some(*end) != newest {
                method.push_str("; newer folders do not yet have this file");
            }
            return Ok((*end, format!("{url}{file_name}"), file_name, method));
        }
        Err(DataError::VintageNotFound {
            what: what.to_string(),
            looked_in: POPEST_ROOT.into(),
        })
    }

    /// Population of incorporated places from the newest Census Bureau city
    /// and town population estimates (`sub-est<year>.csv`).
    pub fn place_population(&mut self) -> Result<PlacePopulation> {
        let (end, url, file_name, method) = self.popest_newest(
            "cities/totals/",
            "city and town population estimates",
            &|y| format!("sub-est{y}.csv"),
        )?;
        let spec = FileSpec {
            dataset_id: "census-popest-place".into(),
            file_name,
            url,
            with_key: false,
            expect: Expect::Data,
            label: format!("city and town population estimates, vintage {end}"),
            meta: census_meta(
                format!(
                    "Annual estimates of the resident population for incorporated places, vintage {end} \
                     (population on July 1, {end})"
                ),
                format!(
                    "Source: U.S. Census Bureau, Population Division, Vintage {end} population estimates."
                ),
                end.to_string(),
                method,
            ),
            checksum: None,
        };
        let bytes = self.read_cached(spec)?;
        Ok(PlacePopulation {
            year: end,
            by_place: parse_place_population(&bytes, end)?,
        })
    }

    /// County resident population from the newest Census Bureau county
    /// population estimates (`co-est<year>-alldata.csv`).
    pub fn county_population(&mut self) -> Result<PopulationTable> {
        let (end, url, file_name, method) =
            self.popest_newest("counties/totals/", "county population estimates", &|y| {
                format!("co-est{y}-alldata.csv")
            })?;
        let spec = FileSpec {
            dataset_id: "census-popest-county".into(),
            file_name,
            url,
            with_key: false,
            expect: Expect::Data,
            label: format!("county population estimates, vintage {end}"),
            meta: census_meta(
                format!(
                    "Annual estimates of the resident population for counties, vintage {end}                      (population on July 1, {end})"
                ),
                format!(
                    "Source: U.S. Census Bureau, Population Division, Vintage {end} population estimates."
                ),
                end.to_string(),
                method,
            ),
            checksum: None,
        };
        let bytes = self.read_cached(spec)?;
        Ok(PopulationTable {
            year: end,
            by_county: parse_popest_counties(&String::from_utf8_lossy(&bytes), end)?,
        })
    }

    /// The national places list from the Census Gazetteer, with the 2020
    /// place-by-county list when it can be read.
    pub fn place_list(&mut self, year: YearChoice) -> Result<(PlaceSet, Option<String>)> {
        let choice = self.discover_year(
            year,
            "a national Gazetteer places file",
            GAZ_ROOT,
            "",
            "_Gazetteer/",
            |s, y| {
                let url = format!("{GAZ_ROOT}{y}_Gazetteer/");
                let l = s.index_text(&url, "Gazetteer year listing", Expect::Html)?;
                let want = format!("{y}_Gaz_place_national.zip");
                Ok(l.names()
                    .contains(&want)
                    .then(|| format!("{want} is listed at {}", l.describe())))
            },
        )?;
        let y = choice.year;
        let file_name = format!("{y}_Gaz_place_national.zip");
        let spec = FileSpec {
            dataset_id: "census-gazetteer-places".into(),
            file_name: file_name.clone(),
            url: format!("{GAZ_ROOT}{y}_Gazetteer/{file_name}"),
            with_key: false,
            expect: Expect::Data,
            label: format!("{y} place list (Census Gazetteer)"),
            meta: census_meta(
                format!("{y} Census Gazetteer places file (national)"),
                format!("Source: U.S. Census Bureau, {y} Gazetteer Files."),
                y.to_string(),
                choice.method,
            ),
            checksum: None,
        };
        let bytes = self.read_cached(spec)?;
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes))
            .map_err(|e| DataError::parse(&file_name, e.to_string()))?;
        let member = crate::archive::find_member(&zip, ".txt")
            .ok_or_else(|| DataError::parse(&file_name, "no .txt file inside"))?;
        let mut raw = Vec::new();
        zip.by_name(&member)
            .map_err(|e| DataError::parse(&file_name, e.to_string()))?
            .read_to_end(&mut raw)
            .map_err(|e| DataError::parse(&file_name, e.to_string()))?;
        let places = parse_gazetteer_places(&String::from_utf8_lossy(&raw))?;

        let rel = FileSpec {
            dataset_id: "census-place-by-county-2020".into(),
            file_name: "national_place_by_county2020.txt".into(),
            url: PLACE_BY_COUNTY_2020_URL.into(),
            with_key: false,
            expect: Expect::Data,
            label: "2020 place-by-county list".into(),
            meta: census_meta(
                "2020 Census place-by-county reference list (national)".into(),
                "Source: U.S. Census Bureau, 2020 Census FIPS codes for places by county.".into(),
                "2020".into(),
                "a fixed 2020 Census reference file; places and counties that changed after 2020 \
                 are not reflected"
                    .into(),
            ),
            checksum: None,
        };
        let (counties_2020, problem) = match self.read_cached(rel) {
            Ok(b) => match parse_place_by_county(&String::from_utf8_lossy(&b)) {
                Ok(m) => (m, None),
                Err(e) => (BTreeMap::new(), Some(e.to_string())),
            },
            Err(e) => (BTreeMap::new(), Some(e.to_string())),
        };
        Ok((
            PlaceSet {
                year: y,
                places,
                counties_2020,
            },
            problem,
        ))
    }

    /// MPO boundaries from the NTAD feature service, generalized by the
    /// server to [`MPO_SIMPLIFY_DEG`] degrees.
    pub fn mpo_boundaries(&mut self) -> Result<MpoSet> {
        let svc_url = format!("{NTAD_MPO_SERVICE}?f=json");
        let svc = self.index_text(&svc_url, "NTAD MPO service description", Expect::Json)?;
        let svc_json: serde_json::Value = serde_json::from_str(&svc.text)
            .map_err(|e| DataError::parse("NTAD MPO service description", e.to_string()))?;
        let desc = svc_json
            .get("serviceDescription")
            .and_then(|d| d.as_str())
            .or_else(|| svc_json.get("description").and_then(|d| d.as_str()))
            .unwrap_or("");
        let terms = svc_json
            .get("copyrightText")
            .and_then(|d| d.as_str())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("not stated by the service")
            .trim()
            .to_string();
        let (compiled, method) = match parse_compiled_date(desc) {
            Some(d) => (
                d.clone(),
                format!(
                    "the compilation date BTS states in the service description ({}), read from {}",
                    d,
                    svc.describe()
                ),
            ),
            None => {
                // `get` keeps a damaged listing record from panicking here.
                let day = retrieval_day(&svc.retrieved_utc).to_string();
                (
                    format!("retrieved-{day}"),
                    format!(
                        "the service description at {} gives no compilation date, so the retrieval \
                         date is used",
                        svc.describe()
                    ),
                )
            }
        };
        let url = format!(
            "{NTAD_MPO_SERVICE}/0/query?where=1%3D1&outFields=MPO_ID,MPO_NAME,STATE&returnGeometry=true\
             &outSR=4326&maxAllowableOffset={MPO_SIMPLIFY_DEG}&geometryPrecision=5&f=geojson"
        );
        let spec = FileSpec {
            dataset_id: "ntad-mpo-boundaries".into(),
            file_name: "ntad_mpo_boundaries_generalized.geojson".into(),
            url,
            with_key: false,
            expect: Expect::Json,
            label: "MPO boundaries (BTS NTAD)".into(),
            meta: DatasetMeta {
                title: format!(
                    "Metropolitan Planning Organization boundaries, NTAD, compiled {compiled} \
                     (generalized by the server to {MPO_SIMPLIFY_DEG} degree, about 100 m)"
                ),
                publisher: BTS_PUBLISHER.into(),
                license: terms,
                attribution: format!(
                    "Source: USDOT Bureau of Transportation Statistics, National Transportation Atlas \
                     Database, Metropolitan Planning Organizations (compiled {compiled} from FHWA), \
                     accessed {{accessed}}."
                ),
                vintage: compiled.clone(),
                vintage_method: method,
            },
            checksum: None,
        };
        let bytes = self.read_cached(spec)?;
        parse_mpo_geojson(&String::from_utf8_lossy(&bytes), &compiled)
    }

    /// Everything the region picker needs. Fails only when the county list
    /// cannot be read; other sources that fail are listed in `problems`.
    pub fn picker_data(&mut self) -> Result<PickerData> {
        let counties = self.county_list(YearChoice::Latest)?;
        let mut problems = Vec::new();
        let mut note = |what: &str, e: &DataError| {
            problems.push(format!("{what} could not be read: {e}"));
        };
        let county_outlines = match self.cb_outlines("county", CbScale::K500, YearChoice::Latest) {
            Ok(o) => Some(o),
            Err(e) => {
                note("County outlines (1:500,000)", &e);
                None
            }
        };
        let map_counties = match self.cb_outlines("county", CbScale::M20, YearChoice::Latest) {
            Ok(o) => Some(o),
            Err(e) => {
                note("County outlines for the map (1:20,000,000)", &e);
                None
            }
        };
        let map_states = match self.cb_outlines("state", CbScale::M20, YearChoice::Latest) {
            Ok(o) => Some(o),
            Err(e) => {
                note("State outlines for the map", &e);
                None
            }
        };
        let population = match self.county_population() {
            Ok(p) => Some(p),
            Err(e) => {
                note("County population estimates", &e);
                None
            }
        };
        let mpos = match self.mpo_boundaries() {
            Ok(m) => Some(m),
            Err(e) => {
                note("MPO boundaries", &e);
                None
            }
        };
        let places = match self.place_list(YearChoice::Latest) {
            Ok((p, prob)) => {
                if let Some(pr) = prob {
                    problems.push(format!(
                        "The 2020 place-by-county list could not be read ({pr}); places are matched \
                         only to the county that holds their center point."
                    ));
                }
                Some(p)
            }
            Err(e) => {
                note("The places list", &e);
                None
            }
        };
        let place_population = match self.place_population() {
            Ok(p) => Some(p),
            Err(e) => {
                problems.push(format!(
                    "City and town population estimates could not be read ({e}); places in a search                      are listed by land area instead of population."
                ));
                None
            }
        };
        Ok(PickerData {
            counties,
            county_outlines,
            map_counties,
            map_states,
            population,
            mpos,
            places,
            place_population,
            problems,
            ledger: self.ledger().clone(),
        })
    }
}

// ---------------------------------------------------------------- queries

fn state_name(usps: &str) -> &'static str {
    STATES
        .iter()
        .find(|s| s.1 == usps)
        .map(|s| s.2)
        .unwrap_or("")
}

/// Text folded for matching: lowercase, accents removed (so "Dona Ana"
/// finds "Do\u{f1}a Ana"), apostrophes and periods dropped (so "obrien"
/// finds "O'Brien" and "st" finds "St."), and every other mark turned into a
/// space (so "winston salem" finds "Winston-Salem").
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let mapped = match c {
            '\u{e0}'..='\u{e5}' | '\u{101}' => 'a',
            '\u{e7}' => 'c',
            '\u{e8}'..='\u{eb}' | '\u{113}' => 'e',
            '\u{ec}'..='\u{ef}' | '\u{12b}' => 'i',
            '\u{f1}' => 'n',
            '\u{f2}'..='\u{f6}' | '\u{f8}' | '\u{14d}' => 'o',
            '\u{f9}'..='\u{fc}' | '\u{16b}' => 'u',
            '\u{fd}' | '\u{ff}' => 'y',
            '\'' | '\u{2018}' | '\u{2019}' | '\u{2bb}' | '`' | '.' => continue,
            c if c.is_ascii_alphanumeric() => c,
            _ => ' ',
        };
        out.push(mapped);
    }
    out
}

fn words(text: &str) -> Vec<String> {
    fold(text).split_whitespace().map(str::to_string).collect()
}

/// The other spelling of a word that names are written both ways with.
fn other_spelling(word: &str) -> Option<&'static str> {
    Some(match word {
        "st" => "saint",
        "saint" => "st",
        "ste" => "sainte",
        "sainte" => "ste",
        "mt" => "mount",
        "mount" => "mt",
        "ft" => "fort",
        "fort" => "ft",
        _ => return None,
    })
}

/// True when the typed word begins `word` or its other spelling. Matching
/// whole-word beginnings, not any run of letters, keeps "or" from matching
/// the middle of "Portland".
fn word_matches(word: &str, typed: &str) -> bool {
    word.starts_with(typed) || other_spelling(word).is_some_and(|o| o.starts_with(typed))
}

/// How well a name matches the typed words, or `None` when some typed word
/// matches neither the name nor the extra words (state, "mpo").
///
/// The class is 0 when the name begins with the first typed word, 1 when a
/// later word of the name does, and 2 when the first typed word matches only
/// an extra word. The second number counts typed words that match the
/// name's first words in order, so "new york" puts New York ahead of New
/// Rochelle, New York.
fn match_class(name: &[String], extra: &[String], typed: &[String]) -> Option<(u8, usize)> {
    let mut first = None;
    for (i, t) in typed.iter().enumerate() {
        let pos = name.iter().position(|w| word_matches(w, t));
        if pos.is_none() && !extra.iter().any(|w| word_matches(w, t)) {
            return None;
        }
        if i == 0 {
            first = pos;
        }
    }
    let lead = typed
        .iter()
        .zip(name)
        .take_while(|(t, w)| word_matches(w, t))
        .count();
    Some((
        match first {
            Some(0) => 0,
            Some(_) => 1,
            None => 2,
        },
        lead,
    ))
}

/// One match before the list is cut: the sort key, then the hit.
struct Candidate {
    class: u8,
    lead: usize,
    population: Option<i64>,
    land_area_m2: i64,
    hit: SearchHit,
}

/// Orders candidates (best class, longest leading match, largest
/// population, then largest land area, then name and ID so the order never
/// depends on anything else) and keeps the first `per_kind`.
fn best(mut c: Vec<Candidate>, per_kind: usize) -> Vec<SearchHit> {
    c.sort_by(|a, b| {
        a.class
            .cmp(&b.class)
            .then(b.lead.cmp(&a.lead))
            .then(a.population.is_none().cmp(&b.population.is_none()))
            .then(b.population.cmp(&a.population))
            .then(b.land_area_m2.cmp(&a.land_area_m2))
            .then_with(|| a.hit.label.cmp(&b.hit.label))
            .then_with(|| a.hit.id.cmp(&b.hit.id))
    });
    c.into_iter().take(per_kind).map(|x| x.hit).collect()
}

/// Names that mean an Island Area, in folded form.
const ISLAND_AREA_WORDS: [&str; 9] = [
    "guam",
    "hagatna",
    "saipan",
    "tinian",
    "northern mariana",
    "american samoa",
    "pago pago",
    "virgin islands",
    "charlotte amalie",
];

impl PickerData {
    pub fn county_name(&self, geoid: &str) -> Option<String> {
        self.counties
            .find(geoid)
            .map(|c| format!("{}, {}", c.name, c.usps))
    }

    /// Searches counties, MPOs, and places by name. A five-digit code finds
    /// a county by GEOID. At most `per_kind` results of each kind; see
    /// [`PickerData::search_page`] for how many matched in all.
    pub fn search(&self, text: &str, per_kind: usize) -> Vec<SearchHit> {
        self.search_page(text, per_kind).hits
    }

    /// Searches counties, MPOs, and places by name.
    ///
    /// Every typed word must begin a word of the name, the state name, or
    /// the state's postal code; accents, apostrophes, periods, and hyphens
    /// do not matter, and "saint", "mount", and "fort" match their short
    /// forms. A five-digit code finds a county, a seven-digit code a place,
    /// and an NTAD ID an MPO. Within each kind the best name matches come
    /// first and, among those, the largest population (counties and
    /// incorporated places; census designated places have no annual
    /// estimate and follow by land area).
    pub fn search_page(&self, text: &str, per_kind: usize) -> SearchPage {
        let typed = words(text);
        let mut page = SearchPage {
            hits: Vec::new(),
            county_matches: 0,
            mpo_matches: 0,
            place_matches: 0,
            note: None,
        };
        if typed.is_empty() {
            return page;
        }
        let code = (typed.len() == 1).then(|| typed[0].as_str());
        let phrase = typed
            .iter()
            .map(|w| if w == "saint" { "st" } else { w.as_str() })
            .collect::<Vec<_>>()
            .join(" ");
        if ISLAND_AREA_WORDS.iter().any(|k| phrase.contains(k)) {
            page.note = Some(ISLAND_AREAS_NOTE.to_string());
        }

        let mut c = Vec::new();
        for co in &self.counties.counties {
            let geoid = co.fips.geoid();
            let m = if code == Some(geoid.as_str()) {
                Some((0, usize::MAX))
            } else {
                let extra = words(&format!("{} {}", co.usps, co.fips.state.name()));
                match_class(&words(&co.name), &extra, &typed)
            };
            if let Some((class, lead)) = m {
                let population = self
                    .population
                    .as_ref()
                    .and_then(|p| p.by_county.get(&geoid).copied());
                c.push(Candidate {
                    class,
                    lead,
                    population,
                    land_area_m2: co.land_area_m2,
                    hit: SearchHit {
                        kind: HitKind::County,
                        label: format!("{}, {}", co.name, co.fips.state.name()),
                        id: geoid,
                        population,
                    },
                });
            }
        }
        page.county_matches = c.len();
        if c.is_empty()
            && let Some(code) = code
            && code.len() == 5
            && code.starts_with("090")
            && code.bytes().all(|b| b.is_ascii_digit())
        {
            page.note = Some(CONNECTICUT_CODES_NOTE.to_string());
        }
        page.hits.extend(best(c, per_kind));

        if let Some(m) = &self.mpos {
            let mut h = Vec::new();
            for mpo in &m.mpos {
                let found = if code == Some(mpo.id.as_str()) {
                    Some((0, usize::MAX))
                } else {
                    let extra = words(&format!("{} {} mpo", mpo.state, state_name(&mpo.state)));
                    match_class(&words(&mpo.name), &extra, &typed)
                };
                if let Some((class, lead)) = found {
                    h.push(Candidate {
                        class,
                        lead,
                        population: None,
                        land_area_m2: 0,
                        hit: SearchHit {
                            kind: HitKind::Mpo,
                            id: mpo.id.clone(),
                            label: format!("{} ({})", mpo.name, state_name(&mpo.state)),
                            population: None,
                        },
                    });
                }
            }
            page.mpo_matches = h.len();
            page.hits.extend(best(h, per_kind));
        }

        if let Some(p) = &self.places {
            let mut h = Vec::new();
            for pl in &p.places {
                let found = if code == Some(pl.geoid.as_str()) {
                    Some((0, usize::MAX))
                } else {
                    let extra = words(&format!("{} {}", pl.usps, state_name(&pl.usps)));
                    match_class(&words(&pl.name), &extra, &typed)
                };
                if let Some((class, lead)) = found {
                    let population = self
                        .place_population
                        .as_ref()
                        .and_then(|t| t.by_place.get(&pl.geoid).copied());
                    h.push(Candidate {
                        class,
                        lead,
                        population,
                        land_area_m2: pl.land_area_m2,
                        hit: SearchHit {
                            kind: HitKind::Place,
                            id: pl.geoid.clone(),
                            label: format!("{}, {}", pl.name, state_name(&pl.usps)),
                            population,
                        },
                    });
                }
            }
            page.place_matches = h.len();
            // Two places in one state can share a name (two Aaronsburg
            // CDPs in Pennsylvania): those get their county in the label.
            let mut seen = BTreeSet::new();
            let mut twice = BTreeSet::new();
            for x in &h {
                if !seen.insert(x.hit.label.clone()) {
                    twice.insert(x.hit.label.clone());
                }
            }
            let mut shown = best(h, per_kind);
            for hit in &mut shown {
                if twice.contains(&hit.label) {
                    let where_ = match self.counties_for_place(&hit.id) {
                        Ok(e) => e
                            .counties
                            .iter()
                            .filter_map(|c| self.counties.find(&c.geoid).map(|i| i.name.clone()))
                            .collect::<Vec<_>>()
                            .join(" and "),
                        Err(_) => String::new(),
                    };
                    hit.label = if where_.is_empty() {
                        format!("{} (place code {})", hit.label, hit.id)
                    } else {
                        format!("{} ({where_})", hit.label)
                    };
                }
            }
            page.hits.extend(shown);
        }
        page
    }

    pub fn mpo(&self, id: &str) -> Option<&Mpo> {
        self.mpos.as_ref()?.mpos.iter().find(|m| m.id == id)
    }

    pub fn place(&self, geoid: &str) -> Option<&Place> {
        let p = self.places.as_ref()?;
        p.places
            .binary_search_by(|x| x.geoid.as_str().cmp(geoid))
            .ok()
            .map(|i| &p.places[i])
    }

    /// The counties an MPO covers, each with the share and the area of the
    /// county inside the MPO boundary.
    ///
    /// Counties with at least [`MPO_MIN_SHARE`] inside are pre-checked
    /// (`counties`). When none reaches it, the county with the largest share
    /// is pre-checked instead, so an MPO that covers a small part of one
    /// large county (Bend, Fairbanks, Lake Havasu) still gets its county.
    /// The rest are listed in `left_out` for the planner to add or not.
    pub fn counties_for_mpo(&self, id: &str) -> Result<Expansion> {
        let mpo = self
            .mpo(id)
            .ok_or_else(|| DataError::Invalid(format!("no MPO with ID {id:?}")))?;
        let outlines = self.county_outlines.as_ref().ok_or_else(|| {
            DataError::Invalid(
                "county outlines are not available, so MPO areas cannot be matched to counties"
                    .into(),
            )
        })?;
        // GEOID, share, shared area in square meters; in GEOID order.
        let mut found: Vec<(String, f64, f64)> = Vec::new();
        for c in &outlines.areas {
            if !c.bbox_intersects(&mpo.area) {
                continue;
            }
            let o = c.overlap_with(&mpo.area);
            let Some(share) = o.share() else {
                continue;
            };
            // Two boundary files never agree exactly along a shared line,
            // so every neighbor has a trace of overlap. Traces are not
            // listed.
            if o.shared_m2 < MPO_TRACE_SQ_MI * SQ_M_PER_SQ_MI && share < MPO_TRACE_SHARE {
                continue;
            }
            found.push((c.id.clone(), share, o.shared_m2));
        }
        let any_pass = found.iter().any(|f| f.1 >= MPO_MIN_SHARE);
        let largest = if any_pass {
            None
        } else {
            // Ties go to the lower GEOID.
            found
                .iter()
                .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|f| f.0.clone())
        };
        let threshold = MPO_MIN_SHARE * 100.0;
        let mut counties = Vec::new();
        let mut left_out = Vec::new();
        for (geoid, share, shared_m2) in found {
            let size = format!(
                "{} percent of the county ({} square miles) is inside the MPO boundary",
                percent_text(share),
                square_miles_text(shared_m2)
            );
            let fallback = largest.as_deref() == Some(geoid.as_str());
            let checked = share >= MPO_MIN_SHARE || fallback;
            let reason = if share >= MPO_MIN_SHARE {
                size
            } else if fallback {
                format!(
                    "{size}. No county reaches {threshold:.0} percent, so the county with the largest \
                     share is pre-checked"
                )
            } else {
                format!(
                    "{size}, below the {threshold:.0} percent needed to be pre-checked. Add it if the \
                     MPO serves this county"
                )
            };
            let m = CountyMatch {
                geoid,
                share: Some(share),
                overlap_m2: Some(shared_m2),
                reason,
            };
            if checked {
                counties.push(m);
            } else {
                left_out.push(m);
            }
        }
        Ok(Expansion {
            counties,
            left_out,
            method: format!(
                "Counties are pre-checked when at least {threshold:.0} percent of their area is inside the {} \
                 boundary (BTS NTAD, compiled {}). Shares and areas are measured from the {} Census county \
                 outlines at {} against the MPO boundary, which the source generalizes to about 100 m. The \
                 two files come from different agencies, so a small share can be a real part of the MPO or \
                 an edge where the files differ: compare with the MPO's own member list. Overlaps under \
                 {MPO_TRACE_SQ_MI} square mile and {:.1} percent of a county are not listed.",
                mpo.name,
                self.mpos
                    .as_ref()
                    .map(|m| m.compiled.as_str())
                    .unwrap_or(""),
                outlines.year,
                outlines.scale.describe(),
                MPO_TRACE_SHARE * 100.0
            ),
        })
    }

    /// The county that holds a point, or failing that the nearest county
    /// outline within [`NEAREST_OUTLINE_MAX_M`], with how it was found.
    /// Only counties in the county list are returned.
    fn county_at(&self, p: LonLat, point_name: &str) -> Option<(String, String)> {
        let o = self.county_outlines.as_ref()?;
        if let Some(c) = o
            .areas
            .iter()
            .find(|c| c.contains(p) && self.counties.find(&c.id).is_some())
        {
            return Some((c.id.clone(), format!("holds {point_name}")));
        }
        // About 0.1 degree is more than 5 km at any latitude in the list.
        let pad = 0.1;
        let mut best: Option<(f64, &Area)> = None;
        for c in &o.areas {
            if p.lon < c.bbox[0] - pad
                || p.lon > c.bbox[2] + pad
                || p.lat < c.bbox[1] - pad
                || p.lat > c.bbox[3] + pad
                || self.counties.find(&c.id).is_none()
            {
                continue;
            }
            let d = c.distance_m(p);
            // Areas are in GEOID order, so a tie keeps the lower GEOID.
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, c));
            }
        }
        let (d, c) = best.filter(|(d, _)| *d <= NEAREST_OUTLINE_MAX_M)?;
        Some((
            c.id.clone(),
            format!(
                "is the nearest county outline to {point_name}, {:.1} km away; the point is in water or \
                 on a shore the outline file leaves out",
                d / 1000.0
            ),
        ))
    }

    /// The counties a place is in.
    ///
    /// The 2020 Census place-by-county list is used when it names at least
    /// one county that is still in the county list. Only when it names none
    /// (a place created after 2020, or one whose counties were replaced, as
    /// in Connecticut) is the county that holds the place's center point
    /// used, from the 1:500,000 county outlines. A center point decides
    /// nothing when the list gives an answer, because a point close to a
    /// county line can fall on the wrong side of a generalized outline.
    /// County codes the list gives that are no longer in the county list are
    /// reported in `left_out`; they cannot be added to a region.
    pub fn counties_for_place(&self, geoid: &str) -> Result<Expansion> {
        let ps = self
            .places
            .as_ref()
            .ok_or_else(|| DataError::Invalid("the places list is not available".into()))?;
        let place = self
            .place(geoid)
            .ok_or_else(|| DataError::Invalid(format!("no place with GEOID {geoid:?}")))?;
        let listed = ps.counties_2020.get(geoid).cloned().unwrap_or_default();
        let mut counties = Vec::new();
        let mut left_out = Vec::new();
        for c in listed {
            if self.counties.find(&c).is_some() {
                counties.push(CountyMatch {
                    geoid: c,
                    share: None,
                    overlap_m2: None,
                    reason: "listed for this place in the 2020 Census place-by-county list".into(),
                });
            } else {
                left_out.push(CountyMatch {
                    geoid: c,
                    share: None,
                    overlap_m2: None,
                    reason: format!(
                        "listed for this place in the 2020 Census place-by-county list, but this county \
                         code is not in the {} county list, so it cannot be added",
                        self.counties.year
                    ),
                });
            }
        }
        let from_list = !counties.is_empty();
        if !from_list {
            let point = format!(
                "the place's center point ({} Gazetteer internal point)",
                ps.year
            );
            if let Some((c, how)) = self.county_at(place.internal_point, &point) {
                counties.push(CountyMatch {
                    geoid: c,
                    share: None,
                    overlap_m2: None,
                    reason: how,
                });
            }
        }
        if counties.is_empty() {
            return Err(DataError::Invalid(format!(
                "no current county was found for {}",
                place.name
            )));
        }
        let method = if from_list {
            format!(
                "Counties that held part of {} in the 2020 Census place-by-county list. A place that grew \
                 into another county after 2020 may need that county added by hand.",
                place.name
            )
        } else {
            format!(
                "The 2020 Census place-by-county list names no county for {} that is in the {} county \
                 list, so the county at its {} Gazetteer center point is used{}.",
                place.name,
                self.counties.year,
                ps.year,
                self.county_outlines
                    .as_ref()
                    .map(|o| format!(
                        " ({} Census county outlines at {})",
                        o.year,
                        o.scale.describe()
                    ))
                    .unwrap_or_default()
            )
        };
        Ok(Expansion {
            counties,
            left_out,
            method,
        })
    }

    /// The regions' facts for a set of counties: population and land area.
    pub fn county_facts(&self, geoid: &str) -> Option<CountyFacts> {
        let c = self.counties.find(geoid)?;
        Some(CountyFacts {
            geoid: geoid.to_string(),
            name: c.name.clone(),
            usps: c.usps.clone(),
            state: c.fips.state.name().to_string(),
            land_area_m2: c.land_area_m2,
            population: self
                .population
                .as_ref()
                .and_then(|p| p.by_county.get(geoid).copied()),
        })
    }
}

/// A share as a planner reads it: "12", "1.7", or "less than 0.1".
fn percent_text(share: f64) -> String {
    let pct = share * 100.0;
    if pct < 0.05 {
        "less than 0.1".into()
    } else if pct < 9.95 {
        format!("{pct:.1}")
    } else {
        format!("{pct:.0}")
    }
}

/// An area in square miles: one decimal below 10, whole miles above.
fn square_miles_text(m2: f64) -> String {
    let sq_mi = m2 / SQ_M_PER_SQ_MI;
    if sq_mi < 0.05 {
        "less than 0.1".into()
    } else if sq_mi < 9.95 {
        format!("{sq_mi:.1}")
    } else {
        format!("{sq_mi:.0}")
    }
}

/// Facts shown for one county.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountyFacts {
    pub geoid: String,
    pub name: String,
    pub usps: String,
    pub state: String,
    pub land_area_m2: i64,
    /// From the population estimates; `None` when not available.
    pub population: Option<i64>,
}

/// GeoJSON for outlines, with coordinates rounded to `decimals` places and
/// repeated points dropped. Properties: `geoid`, `name`.
pub fn outlines_geojson(areas: &[Area], decimals: i32) -> serde_json::Value {
    let f = 10f64.powi(decimals);
    let round = |x: f64| (x * f).round() / f;
    let features: Vec<serde_json::Value> = areas
        .iter()
        .map(|a| {
            let polys: Vec<Vec<Vec<[f64; 2]>>> = a
                .polygons
                .iter()
                .map(|poly| {
                    poly.iter()
                        .map(|ring| {
                            let mut out: Vec<[f64; 2]> = Vec::with_capacity(ring.len());
                            for p in ring {
                                let q = [round(p.lon), round(p.lat)];
                                if out.last() != Some(&q) {
                                    out.push(q);
                                }
                            }
                            out
                        })
                        .filter(|r| r.len() >= 4)
                        .collect::<Vec<_>>()
                })
                .filter(|p| !p.is_empty())
                .collect();
            serde_json::json!({
                "type": "Feature",
                "properties": { "geoid": a.id, "name": a.name },
                "geometry": { "type": "MultiPolygon", "coordinates": polys },
            })
        })
        .collect();
    serde_json::json!({ "type": "FeatureCollection", "features": features })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(id: &str, x0: f64, y0: f64, w: f64, h: f64) -> Area {
        let ring = vec![
            LonLat { lon: x0, lat: y0 },
            LonLat {
                lon: x0 + w,
                lat: y0,
            },
            LonLat {
                lon: x0 + w,
                lat: y0 + h,
            },
            LonLat {
                lon: x0,
                lat: y0 + h,
            },
            LonLat { lon: x0, lat: y0 },
        ];
        Area::new(id.into(), id.into(), vec![vec![ring]])
    }

    fn square(id: &str, x0: f64, y0: f64, s: f64) -> Area {
        rect(id, x0, y0, s, s)
    }

    /// One county for a test list: GEOID, name, postal code, population.
    type TestCounty = (&'static str, &'static str, &'static str, Option<i64>);

    /// A place for a test list: GEOID, name, postal code, center, land area,
    /// counties in the 2020 list, population.
    struct TestPlace {
        geoid: &'static str,
        name: &'static str,
        usps: &'static str,
        at: (f64, f64),
        land: i64,
        counties_2020: &'static [&'static str],
        population: Option<i64>,
    }

    fn place(
        geoid: &'static str,
        name: &'static str,
        usps: &'static str,
        counties_2020: &'static [&'static str],
        population: Option<i64>,
    ) -> TestPlace {
        TestPlace {
            geoid,
            name,
            usps,
            at: (0.5, 0.5),
            land: 1,
            counties_2020,
            population,
        }
    }

    fn picker(
        counties: &[TestCounty],
        outlines: Vec<Area>,
        mpos: Vec<(&str, &str, &str, Area)>,
        places: Vec<TestPlace>,
    ) -> PickerData {
        let mut gaz = String::from(
            "USPS|GEOID|GEOIDFQ|ANSICODE|NAME|ALAND|AWATER|ALAND_SQMI|AWATER_SQMI|INTPTLAT|INTPTLONG\n",
        );
        for (geoid, name, usps, _) in counties {
            gaz.push_str(&format!("{usps}|{geoid}|x|x|{name}|100|0|1|0|0.5|0.5\n"));
        }
        let mut list: Vec<Place> = places
            .iter()
            .map(|p| Place {
                geoid: p.geoid.into(),
                usps: p.usps.into(),
                name: p.name.into(),
                land_area_m2: p.land,
                internal_point: LonLat {
                    lon: p.at.0,
                    lat: p.at.1,
                },
            })
            .collect();
        list.sort_by(|a, b| a.geoid.cmp(&b.geoid));
        PickerData {
            counties: CountyList {
                year: 2026,
                counties: crate::region::parse_gazetteer_counties(&gaz).unwrap(),
            },
            county_outlines: Some(Outlines {
                year: 2025,
                scale: CbScale::K500,
                areas: outlines,
            }),
            map_counties: None,
            map_states: None,
            population: Some(PopulationTable {
                year: 2025,
                by_county: counties
                    .iter()
                    .filter_map(|c| c.3.map(|p| (c.0.to_string(), p)))
                    .collect(),
            }),
            mpos: Some(MpoSet {
                compiled: "2026-03-31".into(),
                mpos: mpos
                    .into_iter()
                    .map(|(id, name, state, area)| Mpo {
                        id: id.into(),
                        name: name.into(),
                        state: state.into(),
                        area,
                    })
                    .collect(),
            }),
            places: Some(PlaceSet {
                year: 2026,
                counties_2020: places
                    .iter()
                    .filter(|p| !p.counties_2020.is_empty())
                    .map(|p| {
                        (
                            p.geoid.to_string(),
                            p.counties_2020.iter().map(|c| c.to_string()).collect(),
                        )
                    })
                    .collect(),
                places: list,
            }),
            place_population: Some(PlacePopulation {
                year: 2025,
                by_place: places
                    .iter()
                    .filter_map(|p| p.population.map(|n| (p.geoid.to_string(), n)))
                    .collect(),
            }),
            problems: vec![],
            ledger: Ledger::default(),
        }
    }

    fn ids(list: &[CountyMatch]) -> Vec<&str> {
        list.iter().map(|c| c.geoid.as_str()).collect()
    }

    #[test]
    fn point_in_polygon_with_hole() {
        let mut a = square("a", 0.0, 0.0, 10.0);
        let hole = square("h", 4.0, 4.0, 2.0).polygons[0][0].clone();
        a.polygons[0].push(hole);
        assert!(a.contains(LonLat { lon: 1.0, lat: 1.0 }));
        assert!(!a.contains(LonLat { lon: 5.0, lat: 5.0 }));
        assert!(!a.contains(LonLat {
            lon: 11.0,
            lat: 5.0
        }));
    }

    /// Overlaps are areas on the sphere, measured to far better than the
    /// 2 percent rule needs. The old method counted points on a 60 by 60
    /// grid of degrees: it was good to about 0.8 percentage point and gave
    /// the southern half of a high-latitude county exactly one half.
    #[test]
    fn overlap_is_an_area_not_a_count_of_grid_points() {
        let county = square("c", 0.0, 0.0, 1.0);
        // Left half: exactly one half at any latitude.
        let o = county.overlap_with(&rect("m", -1.0, -1.0, 1.5, 3.0));
        assert!((o.share().unwrap() - 0.5).abs() < 1e-9, "{o:?}");
        // A 1 by 1 degree cell at the equator: R^2 * (pi/180) * sin(1 degree).
        let exact = EARTH_RADIUS_M * EARTH_RADIUS_M * 1f64.to_radians() * 1f64.to_radians().sin();
        assert!(
            (o.area_m2 / exact - 1.0).abs() < 1e-6,
            "{} vs {exact}",
            o.area_m2
        );
        assert_eq!(
            county.overlap_with(&square("far", 5.0, 5.0, 1.0)).share(),
            Some(0.0)
        );
        let all = county.overlap_with(&square("all", -1.0, -1.0, 3.0));
        assert!((all.share().unwrap() - 1.0).abs() < 1e-12);

        // The southern half of a cell from 60 to 61 degrees north holds more
        // than half its area: (sin 60.5 - sin 60) / (sin 61 - sin 60).
        let north = square("n", 0.0, 60.0, 1.0);
        let south_half = rect("s", -1.0, 59.0, 3.0, 1.5);
        let s = |d: f64| d.to_radians().sin();
        let want = (s(60.5) - s(60.0)) / (s(61.0) - s(60.0));
        let got = north.overlap_with(&south_half).share().unwrap();
        assert!(
            want > 0.5035 && (got - want).abs() < 1e-6,
            "{got} vs {want}"
        );

        // A diagonal cut and a hole: a triangle covering the lower-left half
        // of a small cell, and a county with a hole the MPO fills.
        let small = square("t", 0.0, 0.0, 0.01);
        let tri = Area::new(
            "tri".into(),
            "tri".into(),
            vec![vec![vec![
                LonLat { lon: 0.0, lat: 0.0 },
                LonLat {
                    lon: 0.01,
                    lat: 0.0,
                },
                LonLat {
                    lon: 0.0,
                    lat: 0.01,
                },
                LonLat { lon: 0.0, lat: 0.0 },
            ]]],
        );
        assert!((small.overlap_with(&tri).share().unwrap() - 0.5).abs() < 1e-6);
        let mut donut = square("d", 0.0, 0.0, 1.0);
        donut.polygons[0].push(square("h", 0.25, 0.25, 0.5).polygons[0][0].clone());
        let inside_hole = square("m", 0.25, 0.25, 0.5);
        assert_eq!(donut.overlap_with(&inside_hole).share(), Some(0.0));
    }

    /// The rule the screen states: 2 percent. A county at 1.9 percent is
    /// listed but not pre-checked, one at 2.1 percent is pre-checked, and
    /// each says its share and area.
    #[test]
    fn mpo_prechecks_counties_at_two_percent_and_reports_share_and_area() {
        let counties = [
            ("50001", "Addison County", "VT", Some(37_000)),
            ("50007", "Chittenden County", "VT", Some(170_000)),
            ("50011", "Franklin County", "VT", Some(50_000)),
        ];
        // Three side-by-side one-degree counties. The MPO covers the middle
        // one, 1.9 percent of the left one, and 2.1 percent of the right.
        let outlines = vec![
            square("50001", 0.0, 0.0, 1.0),
            square("50007", 1.0, 0.0, 1.0),
            square("50011", 2.0, 0.0, 1.0),
        ];
        let mpo = rect("m", 1.0 - 0.019, -1.0, 1.0 + 0.019 + 0.021, 3.0);
        let p = picker(
            &counties,
            outlines,
            vec![("50198300", "Chittenden County RPC", "VT", mpo)],
            vec![],
        );
        let e = p.counties_for_mpo("50198300").unwrap();
        assert_eq!(ids(&e.counties), vec!["50007", "50011"]);
        assert_eq!(ids(&e.left_out), vec!["50001"]);
        let left = &e.left_out[0];
        assert!((left.share.unwrap() - 0.019).abs() < 1e-6, "{left:?}");
        assert!(
            left.reason.starts_with("1.9 percent of the county ("),
            "{}",
            left.reason
        );
        assert!(
            left.reason.contains("below the 2 percent needed"),
            "{}",
            left.reason
        );
        assert!(!left.reason.contains("sliver"));
        let right = &e.counties[1];
        assert!((right.share.unwrap() - 0.021).abs() < 1e-6, "{right:?}");
        // 2.1 percent of a one-degree cell at the equator is about 100 square miles.
        let sq_mi = right.overlap_m2.unwrap() / SQ_M_PER_SQ_MI;
        assert!((sq_mi - 100.3).abs() < 0.5, "{sq_mi}");
        assert_eq!(
            right.reason,
            "2.1 percent of the county (100 square miles) is inside the MPO boundary"
        );
        assert!(e.method.contains("at least 2 percent") && e.method.contains("1:500,000"));
        assert!(p.counties_for_mpo("nope").is_err());
    }

    /// Bend, Fairbanks, Lake Havasu, Bullhead City, MatSu, and Albany
    /// (Oregon) returned no county at all, because each covers under
    /// 2 percent of a large county. The county with the largest share is now
    /// pre-checked, and the others stay listed.
    #[test]
    fn mpo_under_two_percent_everywhere_prechecks_the_largest_share() {
        let counties = [
            ("41017", "Deschutes County", "OR", Some(210_000)),
            ("41013", "Crook County", "OR", Some(26_000)),
        ];
        let outlines = vec![
            square("41013", 1.0, 0.0, 1.0),
            square("41017", 0.0, 0.0, 1.0),
        ];
        // 1.7 percent of Deschutes and 0.9 percent of Crook.
        let mpo = rect("m", 1.0 - 0.017, -1.0, 0.017 + 0.009, 3.0);
        let p = picker(
            &counties,
            outlines,
            vec![("41200200", "Bend MPO", "OR", mpo)],
            vec![],
        );
        let e = p.counties_for_mpo("41200200").unwrap();
        assert_eq!(ids(&e.counties), vec!["41017"]);
        assert_eq!(ids(&e.left_out), vec!["41013"]);
        assert!(
            e.counties[0].reason.contains("No county reaches 2 percent")
                && e.counties[0].reason.starts_with("1.7 percent"),
            "{}",
            e.counties[0].reason
        );
    }

    #[test]
    fn mpo_traces_along_a_shared_line_are_not_listed() {
        let counties = [
            ("50007", "Chittenden County", "VT", None),
            ("50011", "Franklin County", "VT", None),
        ];
        // Counties 0.05 degree on a side (about 12 square miles). The MPO
        // covers one and 0.4 percent of the other: about 0.05 square mile.
        let outlines = vec![
            square("50007", 0.0, 0.0, 0.05),
            square("50011", 0.05, 0.0, 0.05),
        ];
        let mpo = rect("m", -0.01, -0.01, 0.06 + 0.0002, 0.07);
        let p = picker(
            &counties,
            outlines,
            vec![("1", "Small MPO", "VT", mpo)],
            vec![],
        );
        let e = p.counties_for_mpo("1").unwrap();
        assert_eq!(ids(&e.counties), vec!["50007"]);
        assert!(e.left_out.is_empty(), "{:?}", e.left_out);
    }

    /// The 2020 list decides when it names a current county. The center
    /// point of Millbourne borough fell in Philadelphia County on the
    /// generalized outlines and added a county the borough is not in.
    #[test]
    fn place_follows_the_2020_list_and_a_center_point_adds_nothing() {
        let counties = [
            ("42045", "Delaware County", "PA", None),
            ("42101", "Philadelphia County", "PA", None),
        ];
        let outlines = vec![
            square("42045", 0.0, 0.0, 1.0),
            square("42101", 1.0, 0.0, 1.0),
        ];
        let mut millbourne = place(
            "4249504",
            "Millbourne borough",
            "PA",
            &["42045"],
            Some(1_200),
        );
        millbourne.at = (1.001, 0.5); // just across the line on the outline
        let p = picker(&counties, outlines, vec![], vec![millbourne]);
        let e = p.counties_for_place("4249504").unwrap();
        assert_eq!(ids(&e.counties), vec!["42045"]);
        assert!(e.left_out.is_empty());
        assert!(
            e.counties[0]
                .reason
                .contains("2020 Census place-by-county list")
        );
        assert!(
            e.method
                .starts_with("Counties that held part of Millbourne borough")
        );
    }

    #[test]
    fn place_with_no_current_county_in_the_list_uses_its_center_point() {
        let counties = [
            ("09190", "Western Connecticut Planning Region", "CT", None),
            (
                "09170",
                "South Central Connecticut Planning Region",
                "CT",
                None,
            ),
        ];
        let outlines = vec![
            square("09170", 1.0, 0.0, 1.0),
            square("09190", 0.0, 0.0, 1.0),
        ];
        let stamford = place("0973000", "Stamford city", "CT", &["09001"], Some(136_000));
        // In water 0.02 degree (about 2.2 km) south of the first outline.
        let mut shore = place(
            "0934460",
            "Groton Long Point borough",
            "CT",
            &["09011"],
            None,
        );
        shore.at = (0.5, -0.02);
        // In water 0.2 degree (about 22 km) away: no county.
        let mut far = place("0999999", "Far Island CDP", "CT", &["09011"], None);
        far.at = (0.5, -0.2);
        // A place created after 2020: not in the list at all.
        let mut new = place("0911111", "New Town CDP", "CT", &[], None);
        new.at = (1.5, 0.5);
        let p = picker(&counties, outlines, vec![], vec![stamford, shore, far, new]);

        let e = p.counties_for_place("0973000").unwrap();
        assert_eq!(ids(&e.counties), vec!["09190"]);
        assert!(
            e.counties[0]
                .reason
                .starts_with("holds the place's center point")
        );
        // The retired code is reported, and says it cannot be added.
        assert_eq!(ids(&e.left_out), vec!["09001"]);
        assert!(e.left_out[0].reason.ends_with("so it cannot be added"));
        assert!(e.method.contains("names no county for Stamford city"));

        let e = p.counties_for_place("0934460").unwrap();
        assert_eq!(ids(&e.counties), vec!["09190"]);
        assert!(
            e.counties[0].reason.contains("nearest county outline")
                && e.counties[0].reason.contains("2.2 km"),
            "{}",
            e.counties[0].reason
        );
        assert!(p.counties_for_place("0999999").is_err());
        assert_eq!(
            ids(&p.counties_for_place("0911111").unwrap().counties),
            vec!["09170"]
        );
    }

    fn search_fixture() -> PickerData {
        let counties = [
            ("35013", "Do\u{f1}a Ana County", "NM", Some(225_000)),
            ("72097", "Mayag\u{fc}ez Municipio", "PR", None),
            ("41051", "Multnomah County", "OR", Some(790_000)),
            ("41067", "Washington County", "OR", Some(610_000)),
            ("01129", "Washington County", "AL", Some(15_000)),
            ("05143", "Washington County", "AR", Some(260_000)),
            ("29510", "St. Louis city", "MO", Some(280_000)),
            ("29189", "St. Louis County", "MO", Some(990_000)),
            ("19141", "O'Brien County", "IA", Some(14_000)),
            ("42027", "Centre County", "PA", Some(160_000)),
            ("42125", "Washington County", "PA", Some(210_000)),
            ("50007", "Chittenden County", "VT", Some(170_000)),
        ];
        let places = vec![
            place("4159000", "Portland city", "OR", &["41051"], Some(630_000)),
            place("2360545", "Portland city", "ME", &["50007"], Some(69_000)),
            place("0860765", "Portland CDP", "CO", &["50007"], None),
            place("4262264", "Portland borough", "PA", &["42027"], Some(500)),
            place(
                "0811810",
                "Ca\u{f1}on City city",
                "CO",
                &["50007"],
                Some(17_000),
            ),
            place("1312932", "Canon city", "GA", &["50007"], Some(700)),
            place(
                "2758000",
                "Saint Paul city",
                "MN",
                &["50007"],
                Some(300_000),
            ),
            place(
                "3775000",
                "Winston-Salem city",
                "NC",
                &["50007"],
                Some(250_000),
            ),
            place("4200100", "Aaronsburg CDP", "PA", &["42027"], None),
            place("4200104", "Aaronsburg CDP", "PA", &["42125"], None),
            place("0668000", "Samoa CDP", "CA", &["50007"], None),
        ];
        let mpo = square("m", 0.0, 0.0, 1.0);
        picker(
            &counties,
            vec![],
            vec![
                ("41196500", "Metro", "OR", mpo.clone()),
                (
                    "29197300",
                    "East-West Gateway Council of Government",
                    "MO",
                    mpo,
                ),
            ],
            places,
        )
    }

    fn labels(p: &SearchPage, kind: HitKind) -> Vec<&str> {
        p.hits
            .iter()
            .filter(|h| h.kind == kind)
            .map(|h| h.label.as_str())
            .collect()
    }

    /// The largest match comes first, and a state narrows the list. Before,
    /// results were alphabetical and "or" matched inside "Portland", so
    /// "portland or" could not bring up Portland, Oregon.
    #[test]
    fn search_puts_the_largest_match_first_and_matches_whole_words() {
        let p = search_fixture();
        let page = p.search_page("portland", 8);
        assert_eq!(
            labels(&page, HitKind::Place),
            vec![
                "Portland city, Oregon",
                "Portland city, Maine",
                "Portland borough, Pennsylvania",
                "Portland CDP, Colorado",
            ]
        );
        assert_eq!(page.hits[0].population, Some(630_000));
        assert_eq!(
            labels(&p.search_page("portland or", 8), HitKind::Place),
            vec!["Portland city, Oregon"]
        );
        assert_eq!(
            labels(&p.search_page("Portland, Maine", 8), HitKind::Place),
            vec!["Portland city, Maine"]
        );
        // Counties: population order, not state order.
        assert_eq!(
            labels(&p.search_page("washington", 8), HitKind::County),
            vec![
                "Washington County, Oregon",
                "Washington County, Arkansas",
                "Washington County, Pennsylvania",
                "Washington County, Alabama",
            ]
        );
        // Codes still work: county, place, and MPO.
        assert_eq!(p.search("50007", 5)[0].id, "50007");
        assert_eq!(p.search("4159000", 5)[0].label, "Portland city, Oregon");
        assert_eq!(p.search("41196500", 5)[0].kind, HitKind::Mpo);
        assert!(p.search("   ", 5).is_empty());
        // The compatible short form returns the same hits.
        assert_eq!(p.search("portland", 8), page.hits);
    }

    #[test]
    fn search_says_how_many_matched_when_the_list_is_cut() {
        let p = search_fixture();
        let page = p.search_page("washington", 2);
        assert_eq!(labels(&page, HitKind::County).len(), 2);
        assert_eq!(page.county_matches, 4);
        let page = p.search_page("portland", 3);
        assert_eq!(
            (labels(&page, HitKind::Place).len(), page.place_matches),
            (3, 4)
        );
        assert_eq!(p.search_page("chittenden", 8).county_matches, 1);
    }

    #[test]
    fn search_ignores_accents_punctuation_and_saint_spellings() {
        let p = search_fixture();
        let first = |q: &str, kind: HitKind| -> Option<String> {
            labels(&p.search_page(q, 8), kind)
                .first()
                .map(|s| s.to_string())
        };
        assert_eq!(
            first("dona ana", HitKind::County).as_deref(),
            Some("Do\u{f1}a Ana County, New Mexico")
        );
        assert_eq!(
            first("DO\u{d1}A ANA", HitKind::County).as_deref(),
            Some("Do\u{f1}a Ana County, New Mexico")
        );
        assert_eq!(
            first("mayaguez", HitKind::County).as_deref(),
            Some("Mayag\u{fc}ez Municipio, Puerto Rico")
        );
        // The larger place first: Canon City, Colorado, ahead of Canon, Georgia.
        assert_eq!(
            first("canon city", HitKind::Place).as_deref(),
            Some("Ca\u{f1}on City city, Colorado")
        );
        assert_eq!(
            first("obrien", HitKind::County).as_deref(),
            Some("O'Brien County, Iowa")
        );
        assert_eq!(
            first("o'brien", HitKind::County).as_deref(),
            Some("O'Brien County, Iowa")
        );
        assert_eq!(
            first("winston salem", HitKind::Place).as_deref(),
            Some("Winston-Salem city, North Carolina")
        );
        assert_eq!(
            first("saint louis", HitKind::County).as_deref(),
            Some("St. Louis County, Missouri")
        );
        assert_eq!(
            first("st. louis", HitKind::County).as_deref(),
            Some("St. Louis County, Missouri")
        );
        // While the word is still being typed, too.
        assert_eq!(
            first("sai lou", HitKind::County).as_deref(),
            Some("St. Louis County, Missouri")
        );
        assert_eq!(
            first("st paul", HitKind::Place).as_deref(),
            Some("Saint Paul city, Minnesota")
        );
        assert_eq!(
            fold("Coeur d'Alene / Ca\u{f1}on-City"),
            "coeur dalene   canon city"
        );
    }

    #[test]
    fn search_tells_two_places_with_one_name_apart_and_explains_what_is_not_covered() {
        let p = search_fixture();
        assert_eq!(
            labels(&p.search_page("aaronsburg", 8), HitKind::Place),
            vec![
                "Aaronsburg CDP, Pennsylvania (Centre County)",
                "Aaronsburg CDP, Pennsylvania (Washington County)",
            ]
        );
        for q in [
            "guam",
            "Saipan",
            "pago pago",
            "american samoa",
            "us virgin islands",
        ] {
            assert_eq!(
                p.search_page(q, 8).note.as_deref(),
                Some(ISLAND_AREAS_NOTE),
                "{q}"
            );
        }
        // A real place called Samoa is still found, with no note.
        let page = p.search_page("samoa", 8);
        assert_eq!(
            (labels(&page, HitKind::Place).len(), &page.note),
            (1, &None)
        );
        assert_eq!(
            p.search_page("09001", 8).note.as_deref(),
            Some(CONNECTICUT_CODES_NOTE)
        );
        assert_eq!(p.search_page("50007", 8).note, None);
    }

    #[test]
    fn damaged_listing_date_does_not_panic() {
        assert_eq!(retrieval_day("2026-11-15T20:19:23Z"), "2026-11-15");
        assert_eq!(retrieval_day("2026"), "2026");
        assert_eq!(retrieval_day(""), "");
        assert_eq!(retrieval_day("2026-11-1\u{e9}"), "2026-11-1\u{e9}");
    }

    #[test]
    fn place_population_file() {
        let csv = b"SUMLEV,STATE,COUNTY,PLACE,COUSUB,CONCIT,PRIMGEO_FLAG,FUNCSTAT,NAME,STNAME,ESTIMATESBASE2020,POPESTIMATE2024,POPESTIMATE2025\n\
                    040,01,000,00000,00000,00000,0,A,Alabama,Alabama,5025437,5163055,5193088\n\
                    162,01,000,00124,00000,00000,0,A,Abbeville city,Alabama,2355,2391,2378\n\
                    162,35,000,25170,00000,00000,0,A,\"Espa\xf1ola city\",New Mexico,10526,10300,10250\n\
                    157,01,001,03220,00000,00000,1,A,Autaugaville town (pt.),Alabama,795,790,788\n";
        let m = parse_place_population(csv, 2025).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m["0100124"], 2378);
        assert_eq!(m["3525170"], 10250);
        assert!(parse_place_population(csv, 2026).is_err());
        assert!(
            parse_place_population(
                b"SUMLEV,STATE,PLACE,POPESTIMATE2025\n040,01,00000,5\n",
                2025
            )
            .is_err()
        );
    }

    #[test]
    fn parsers() {
        let pop = "SUMLEV,REGION,DIVISION,STATE,COUNTY,STNAME,CTYNAME,ESTIMATESBASE2020,POPESTIMATE2024,POPESTIMATE2025\n\
                   040,1,1,50,000,Vermont,Vermont,1,2,648000\n\
                   050,1,1,50,007,Vermont,Chittenden County,1,2,170123\n";
        let m = parse_popest_counties(pop, 2025).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m["50007"], 170_123);
        assert!(parse_popest_counties(pop, 2026).is_err());

        let places = "USPS|GEOID|GEOIDFQ|ANSICODE|NAME|LSAD|FUNCSTAT|ALAND|AWATER|ALAND_SQMI|AWATER_SQMI|INTPTLAT|INTPTLONG\n\
                      VT|5010675|1600000US5010675|x|Burlington city|25|A|26900000|1|1|1|44.48|-73.22\n";
        let p = parse_gazetteer_places(places).unwrap();
        assert_eq!(p[0].geoid, "5010675");
        assert_eq!(p[0].internal_point.lon, -73.22);

        let pbc = "STATE|STATEFP|COUNTYFP|COUNTYNAME|PLACEFP|PLACENS|PLACENAME|TYPE|CLASSFP|FUNCSTAT\n\
                   GA|13|121|Fulton County|04000|x|Atlanta city|INCORPORATED PLACE|C1|A\n\
                   GA|13|089|DeKalb County|04000|x|Atlanta city|INCORPORATED PLACE|C1|A\n";
        let m = parse_place_by_county(pbc).unwrap();
        assert_eq!(m["1304000"], vec!["13089", "13121"]);

        assert_eq!(
            parse_compiled_date("The MPO dataset was compiled on March 31, 2026 from the FHWA")
                .as_deref(),
            Some("2026-03-31")
        );
        assert_eq!(parse_compiled_date("no date here"), None);

        let gj = r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"MPO_ID":"50198300","MPO_NAME":"Chittenden County RPC","STATE":"VT"},
             "geometry":{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}},
            {"type":"Feature","properties":{"MPO_ID":"1","MPO_NAME":"A MPO","STATE":"HI"},
             "geometry":{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]]],[[[5,5],[6,5],[6,6],[5,5]]]]}}]}"#;
        let s = parse_mpo_geojson(gj, "2026-03-31").unwrap();
        assert_eq!(s.mpos.len(), 2);
        assert_eq!(s.mpos[0].name, "A MPO");
        assert_eq!(s.mpos[0].area.polygons.len(), 2);
        let cut = r#"{"type":"FeatureCollection","exceededTransferLimit":true,"features":[]}"#;
        assert!(parse_mpo_geojson(cut, "x").is_err());

        let g = outlines_geojson(&[square("a", 0.123456, 0.0, 1.0)], 3);
        assert_eq!(
            g["features"][0]["geometry"]["coordinates"][0][0][0][0],
            0.123
        );
    }
}

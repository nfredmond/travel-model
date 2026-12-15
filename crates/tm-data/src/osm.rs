//! OpenStreetMap roads, paths, and the nodes a network builder needs, for a
//! region, from Geofabrik extracts.
//!
//! [`DataSession::osm_network`] compares the smallest Geofabrik extract
//! covering all counties with the combined area of the extracts covering
//! each state's study counties. It downloads each required file once,
//! resumes interrupted transfers and checks Geofabrik's published MD5.
//! A state extract stops near the state line, so where the buffer
//! reaches past it and a road in the extract crosses into the next extract,
//! that extract is read too ([`neighbor_candidates`]); otherwise a divided
//! highway into the next state would end a few hundred meters past the line
//! and drop out of the network. What it returns, [`OsmNetworkData`], is **unfiltered source
//! data**: every way with a `highway` tag that has at least one node in the
//! buffered region, with all of its tags exactly as published, its ordered
//! node references, and the coordinates of those nodes. No tag is
//! interpreted, no speed or capacity is assigned, and no way is dropped by
//! class. Turning this into a model network is the network builder's job.
//!
//! The extracted data is cached in a compact file (format described at
//! [`encode_region_file`]) so the PBF is read once per region and extract.
//!
//! OpenStreetMap data is under the Open Database License. The required
//! attribution is [`OSM_ATTRIBUTION`], and a network built from this data and
//! shared must stay under the ODbL ([`OSM_LICENSE`]).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use osmpbf::{BlobDecode, BlobReader, Element, ElementReader};
use serde::{Deserialize, Serialize};

use crate::cache::NetworkMode;
use crate::error::{DataError, MissingItem, Result};
use crate::fetch::{CancelFlag, Expect};
use crate::geo::{EARTH_RADIUS_M, RegionShape, approx_area_m2, polyline_length_m};
use crate::md5;
use crate::provenance::{DatasetMeta, ExtractSource, PublisherChecksum, Severity};
use crate::region::{LonLat, Region};
use crate::session::{CachedFile, DataSession, FileSpec};
use crate::snapshot::{SnapshotMeta, age_days, age_secs, stamp_of};
use crate::tiger::{Boundaries, TigerLayer};
use crate::utc;
use crate::vintage::YearChoice;

/// Geofabrik's catalog of extracts, with their boundaries.
pub const GEOFABRIK_INDEX_URL: &str = "https://download.geofabrik.de/index-v1.json";

/// The attribution OpenStreetMap requires wherever its data is shown.
pub const OSM_ATTRIBUTION: &str = "\u{a9} OpenStreetMap contributors";

/// The terms for OpenStreetMap data, as the app displays them.
pub const OSM_LICENSE: &str = "Open Database License (ODbL) 1.0, \
     https://opendatacommons.org/licenses/odbl/1-0/. Show the attribution \"\u{a9} OpenStreetMap \
     contributors\" and say the data is available under the ODbL (see \
     https://www.openstreetmap.org/copyright). A road network or any other database built from \
     this data and shared with others must also be offered under the ODbL.";

/// Publisher named in the ledger for Geofabrik files.
pub const GEOFABRIK_PUBLISHER: &str = "Geofabrik GmbH (download server), from OpenStreetMap data";

/// Default buffer around the region's counties, in meters.
pub const DEFAULT_BUFFER_M: f64 = 5_000.0;

/// Node keys that make a node worth keeping even when no extracted way uses
/// it, provided it lies in the buffered region. Tagged nodes that an extracted
/// way uses are always kept, whatever their keys.
pub const NODE_TAG_KEYS: [&str; 7] = [
    "highway",
    "barrier",
    "crossing",
    "railway",
    "public_transport",
    "traffic_calming",
    "traffic_signals",
];

/// Nodes within this distance beyond the buffer are remembered on the first
/// read, so most ways that leave the region need no further pass.
const NEAR_MARGIN_M: f64 = 20_000.0;

/// Version of the cached region file format.
pub const OSM_REGION_FORMAT_VERSION: u32 = 1;

const MAGIC: &[u8; 8] = b"TMOSMREG";

/// Settings for [`DataSession::osm_network`].
#[derive(Clone, Debug)]
pub struct OsmOptions {
    /// Buffer around the counties, in meters. Ways with a node within this
    /// distance of the region are kept, so routes that leave the region and
    /// come back stay connected.
    pub buffer_m: f64,
    /// Download a newer extract when the cached one was retrieved longer ago
    /// than this. `None` (the default) re-uses any cached extract, so a state
    /// file is downloaded once; the ledger notes its age.
    pub max_age: Option<Duration>,
    /// Use this Geofabrik extract ID (for example `us/vermont`) instead of
    /// choosing one.
    pub extract_id: Option<String>,
}

impl Default for OsmOptions {
    fn default() -> Self {
        Self {
            buffer_m: DEFAULT_BUFFER_M,
            max_age: None,
            extract_id: None,
        }
    }
}

/// One extract in Geofabrik's catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct GeofabrikExtract {
    /// Catalog ID, for example `us/vermont` or `norcal`.
    pub id: String,
    pub name: String,
    pub parent: Option<String>,
    /// The `-latest.osm.pbf` URL, which redirects to a dated file.
    pub pbf_url: String,
    /// Boundary polygons (exterior ring first, then holes).
    pub polygons: Vec<Vec<Vec<LonLat>>>,
    /// Approximate area in square meters, used to pick the smallest.
    pub area_m2: f64,
}

/// Parses Geofabrik's `index-v1.json`. Extracts without a PBF URL or without
/// a boundary are skipped. The result is sorted by ID.
pub fn parse_geofabrik_index(text: &str) -> Result<Vec<GeofabrikExtract>> {
    let file = "Geofabrik index-v1.json";
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| DataError::parse(file, e.to_string()))?;
    let feats = v["features"]
        .as_array()
        .ok_or_else(|| DataError::parse(file, "no features array"))?;
    let ring = |r: &serde_json::Value| -> Option<Vec<LonLat>> {
        r.as_array()?
            .iter()
            .map(|p| {
                Some(LonLat {
                    lon: p.get(0)?.as_f64()?,
                    lat: p.get(1)?.as_f64()?,
                })
            })
            .collect()
    };
    let polygon = |p: &serde_json::Value| -> Option<Vec<Vec<LonLat>>> {
        p.as_array()?.iter().map(ring).collect()
    };
    let mut out = Vec::new();
    for f in feats {
        let p = &f["properties"];
        let (Some(id), Some(pbf)) = (p["id"].as_str(), p["urls"]["pbf"].as_str()) else {
            continue;
        };
        let g = &f["geometry"];
        let polys: Option<Vec<Vec<Vec<LonLat>>>> = match g["type"].as_str() {
            Some("Polygon") => polygon(&g["coordinates"]).map(|p| vec![p]),
            Some("MultiPolygon") => g["coordinates"]
                .as_array()
                .and_then(|a| a.iter().map(polygon).collect()),
            _ => None,
        };
        let Some(polygons) = polys.filter(|p| !p.is_empty()) else {
            continue;
        };
        out.push(GeofabrikExtract {
            id: id.to_string(),
            name: p["name"].as_str().unwrap_or(id).to_string(),
            parent: p["parent"].as_str().map(str::to_string),
            pbf_url: pbf.to_string(),
            area_m2: approx_area_m2(&polygons),
            polygons,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

// Screen the catalog before allocating latitude bands and a grid. A full
// catalog includes continents and hundreds of distant regional extracts.
fn extract_bounds(e: &GeofabrikExtract) -> crate::geo::BBox {
    let mut b = crate::geo::BBox {
        min_lon: f64::INFINITY,
        min_lat: f64::INFINITY,
        max_lon: f64::NEG_INFINITY,
        max_lat: f64::NEG_INFINITY,
    };
    for p in e.polygons.iter().flatten().flatten() {
        b.min_lon = b.min_lon.min(p.lon);
        b.min_lat = b.min_lat.min(p.lat);
        b.max_lon = b.max_lon.max(p.lon);
        b.max_lat = b.max_lat.max(p.lat);
    }
    b
}

fn extract_shape(e: &GeofabrikExtract) -> Result<RegionShape> {
    let rings: Vec<Vec<LonLat>> = e.polygons.iter().flatten().cloned().collect();
    RegionShape::new(&rings, 0.0)
}

/// The smallest extract (by area) whose boundary contains every vertex of
/// the region's polygons, with the number of extracts that qualified. Ties go
/// to the lower ID.
pub fn choose_extract<'a>(
    extracts: &'a [GeofabrikExtract],
    region: &RegionShape,
) -> Option<(&'a GeofabrikExtract, usize)> {
    let rb = region.bbox();
    let mut best: Option<&GeofabrikExtract> = None;
    let mut n = 0;
    for e in extracts {
        let eb = extract_bounds(e);
        if !(eb.min_lon <= rb.min_lon
            && eb.max_lon >= rb.max_lon
            && eb.min_lat <= rb.min_lat
            && eb.max_lat >= rb.max_lat)
        {
            continue;
        }
        let Ok(s) = extract_shape(e) else { continue };
        if !region.vertices().all(|v| s.in_polygon(v)) {
            continue;
        }
        n += 1;
        if best.is_none_or(|b| e.area_m2 < b.area_m2 || (e.area_m2 == b.area_m2 && e.id < b.id)) {
            best = Some(e);
        }
    }
    best.map(|b| (b, n))
}

/// Choose the same input files for the download estimate, roads and lots.
/// A border county can have an isolated road system, so every selected
/// state's file is required even if no crossing is found in the first one.
/// The second return value counts qualifying whole-region extracts.
pub(crate) fn choose_extracts<'a>(
    catalog: &'a [GeofabrikExtract],
    counties: &Boundaries,
    polygon: &RegionShape,
) -> Option<(Vec<&'a GeofabrikExtract>, usize)> {
    let whole = choose_extract(catalog, polygon);
    let single = || whole.map(|(e, n)| (vec![e], n));
    let mut states = BTreeMap::<&str, Vec<_>>::new();
    for county in &counties.features {
        let Some(state) = county
            .geoid
            .get(..2)
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        else {
            return single();
        };
        states.entry(state).or_default().push(county);
    }
    if states.len() < 2 {
        return single();
    }
    let mut required = BTreeMap::new();
    for group in states.values() {
        let rings: Vec<_> = group
            .iter()
            .flat_map(|f| f.rings.iter().map(|r| r.points.clone()))
            .collect();
        let Ok(part) = RegionShape::new(&rings, 0.0) else {
            return single();
        };
        let Some((extract, _)) = choose_extract(catalog, &part) else {
            return single();
        };
        required.insert(extract.id.as_str(), extract);
    }
    let area = required.values().map(|e| e.area_m2).sum::<f64>();
    if !area.is_finite() || area <= 0.0 || whole.is_some_and(|(e, _)| area >= e.area_m2) {
        return single();
    }
    Some((
        required.into_values().collect(),
        whole.map_or(0, |(_, n)| n),
    ))
}

struct ExtractPlan {
    primary: GeofabrikExtract,
    additional: Vec<GeofabrikExtract>,
    method: String,
    catalog: Vec<GeofabrikExtract>,
}

impl ExtractPlan {
    fn shapes(&self) -> Result<Vec<RegionShape>> {
        std::iter::once(&self.primary)
            .chain(&self.additional)
            .map(extract_shape)
            .collect()
    }

    fn names(&self) -> String {
        std::iter::once(&self.primary)
            .chain(&self.additional)
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>()
            .join(" and ")
    }
}

/// Counts sample points at the buffer distance from the region's boundary
/// (eight directions from up to 2,000 boundary vertices) that fall outside
/// the extract. Returns (samples, outside).
#[cfg(test)]
fn buffer_beyond_extract(region: &RegionShape, ex: &RegionShape, buffer_m: f64) -> (usize, usize) {
    let pts = buffer_test_points(region, buffer_m);
    let out = pts.iter().filter(|p| !ex.in_polygon(**p)).count();
    (pts.len(), out)
}

/// The test points of [`buffer_beyond_extract`]: eight directions at the
/// buffer distance from up to 2,000 of the region's boundary vertices.
fn buffer_test_points(region: &RegionShape, buffer_m: f64) -> Vec<LonLat> {
    if buffer_m <= 0.0 {
        return Vec::new();
    }
    let verts: Vec<LonLat> = region.vertices().collect();
    let step = verts.len().div_ceil(2000).max(1);
    let m_per_deg = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
    let mut out = Vec::new();
    for v in verts.iter().step_by(step) {
        for k in 0..8 {
            let a = k as f64 * std::f64::consts::FRAC_PI_4;
            out.push(LonLat {
                lon: v.lon + buffer_m * libm::cos(a) / (m_per_deg * libm::cos(v.lat.to_radians())),
                lat: v.lat + buffer_m * libm::sin(a) / m_per_deg,
            });
        }
    }
    out
}

/// Version of the rule that adds neighboring extracts. It is part of the
/// cached region file's key, so a file made under another rule is not
/// reused.
const NEIGHBOR_RULE: u32 = 1;

/// Extracts that may hold the roads in the part of the buffer the region's
/// own extract (`chosen`) does not cover, sorted by ID.
///
/// A Geofabrik state extract stops near the state line. A region on that
/// line then loses every road beyond it, though its buffer asks for 5 km of
/// them: a divided highway that crosses into the next state ends a few
/// hundred meters past the line, its one-way carriageways become dead ends,
/// and the network drops them, so the highway has no external station. For
/// each buffer test point outside `chosen`, this takes the smallest extract
/// (by area, ties to the lower ID) that contains the point, other than
/// `chosen` and other than an extract that contains the whole region (a
/// parent such as a continent, which would have been chosen if it were the
/// right size).
pub fn neighbor_candidates<'a>(
    extracts: &'a [GeofabrikExtract],
    chosen: &GeofabrikExtract,
    region: &RegionShape,
    buffer_m: f64,
) -> Vec<&'a GeofabrikExtract> {
    let Ok(own) = extract_shape(chosen) else {
        return Vec::new();
    };
    neighbors_outside(extracts, &[own], region, buffer_m)
}

fn neighbors_outside<'a>(
    extracts: &'a [GeofabrikExtract],
    required: &[RegionShape],
    region: &RegionShape,
    buffer_m: f64,
) -> Vec<&'a GeofabrikExtract> {
    let outside: Vec<LonLat> = buffer_test_points(region, buffer_m)
        .into_iter()
        .filter(|p| !required.iter().any(|s| s.in_polygon(*p)))
        .collect();
    if outside.is_empty() {
        return Vec::new();
    }
    let rb = region.bbox().expanded_m(buffer_m);
    let near: Vec<(&GeofabrikExtract, RegionShape)> = extracts
        .iter()
        .filter(|e| extract_bounds(e).intersects(&rb))
        .filter_map(|e| extract_shape(e).ok().map(|s| (e, s)))
        .filter(|(_, s)| !region.vertices().all(|v| s.in_polygon(v)))
        .collect();
    let mut picked: Vec<&GeofabrikExtract> = Vec::new();
    for p in &outside {
        let best = near
            .iter()
            .filter(|(_, s)| s.in_polygon(*p))
            .min_by(|(a, _), (b, _)| a.area_m2.total_cmp(&b.area_m2).then(a.id.cmp(&b.id)));
        if let Some((e, _)) = best
            && !picked.iter().any(|x| x.id == e.id)
        {
            picked.push(e);
        }
    }
    picked.sort_by(|a, b| a.id.cmp(&b.id));
    picked
}

/// True when a road read from the region's extract leads into `shape`: a
/// node that an extracted way uses lies in the buffered region and inside
/// `shape`. Geofabrik extracts keep a way that crosses their boundary whole,
/// so a road that crosses the state line shows here; a neighbor that no road
/// enters (across a lake, say) adds nothing the network could reach.
fn road_enters(nodes: &[OsmNode], ways: &[OsmWay], shape: &RegionShape) -> bool {
    let mut used: Vec<i64> = ways
        .iter()
        .flat_map(|w| w.node_ids.iter().copied())
        .collect();
    used.sort_unstable();
    used.dedup();
    nodes
        .iter()
        .any(|n| n.in_region && used.binary_search(&n.id).is_ok() && shape.in_polygon(n.lonlat()))
}

/// Joins what was read from the region's extract with what was read from
/// neighboring extracts. An element in more than one extract is kept as the
/// region's own extract has it (then the first neighbor's, in the order
/// given), so the result does not depend on which extract is newer. Missing
/// node references are counted again over the joined data.
fn join_extracts(own: PbfExtract, more: Vec<PbfExtract>) -> PbfExtract {
    let mut nodes = own.nodes;
    let mut ways = own.ways;
    let mut passes = own.passes;
    let mut bad = own.undecodable_tag_elements;
    for x in more {
        nodes.extend(x.nodes);
        ways.extend(x.ways);
        passes += x.passes;
        bad += x.undecodable_tag_elements;
    }
    // Stable sorts keep the first copy of each ID ahead of later ones.
    nodes.sort_by_key(|n| n.id);
    nodes.dedup_by_key(|n| n.id);
    ways.sort_by_key(|w| w.id);
    ways.dedup_by_key(|w| w.id);
    let missing = ways
        .iter()
        .flat_map(|w| w.node_ids.iter())
        .filter(|id| nodes.binary_search_by_key(*id, |n| n.id).is_err())
        .count() as u64;
    PbfExtract {
        nodes,
        ways,
        missing_node_refs: missing,
        undecodable_tag_elements: bad,
        passes,
    }
}

/// A neighboring extract read into a region file: its ID and the SHA-256 of
/// the PBF file it was read from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct NeighborStamp {
    extract_id: String,
    pbf_sha256: String,
}

/// A neighboring extract's PBF file as the session found it.
struct NeighborPbf {
    path: std::path::PathBuf,
    sha256: String,
    /// Its data timestamp.
    vintage: String,
}

/// Facts from a PBF file header.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PbfHeader {
    /// Seconds since 1970 of the last OpenStreetMap change included.
    pub replication_timestamp: Option<i64>,
    pub replication_sequence: Option<i64>,
    pub replication_base_url: Option<String>,
    pub writing_program: Option<String>,
    pub required_features: Vec<String>,
}

fn pbf_err(path: &Path, e: impl std::fmt::Display) -> DataError {
    DataError::parse(path.display().to_string(), e.to_string())
}

/// Reads the header block of a PBF file.
pub fn read_pbf_header(path: &Path) -> Result<PbfHeader> {
    let mut reader = BlobReader::from_path(path).map_err(|e| pbf_err(path, e))?;
    if let Some(blob) = reader.next() {
        let blob = blob.map_err(|e| pbf_err(path, e))?;
        if let BlobDecode::OsmHeader(h) = blob.decode().map_err(|e| pbf_err(path, e))? {
            return Ok(PbfHeader {
                replication_timestamp: h.osmosis_replication_timestamp(),
                replication_sequence: h.osmosis_replication_sequence_number(),
                replication_base_url: h.osmosis_replication_base_url().map(str::to_string),
                writing_program: h.writing_program().map(str::to_string),
                required_features: h.required_features().to_vec(),
            });
        }
    }
    Err(pbf_err(
        path,
        "the file does not start with an OSMHeader block",
    ))
}

/// An OpenStreetMap node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsmNode {
    pub id: i64,
    /// The object version, when the file carries it.
    pub version: Option<i32>,
    /// Latitude in units of 1e-7 degree (WGS84), as stored by OpenStreetMap.
    pub lat_e7: i32,
    /// Longitude in units of 1e-7 degree (WGS84).
    pub lon_e7: i32,
    /// True when the node lies in the buffered region.
    pub in_region: bool,
    /// Every tag, in the order the file lists them.
    pub tags: Vec<(String, String)>,
}

impl OsmNode {
    pub fn lonlat(&self) -> LonLat {
        LonLat {
            lon: self.lon_e7 as f64 * 1e-7,
            lat: self.lat_e7 as f64 * 1e-7,
        }
    }
    pub fn tag(&self, key: &str) -> Option<&str> {
        tag_of(&self.tags, key)
    }
}

/// An OpenStreetMap way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsmWay {
    pub id: i64,
    pub version: Option<i32>,
    /// Node IDs in order. A closed way repeats its first node at the end.
    pub node_ids: Vec<i64>,
    /// Every tag, in the order the file lists them.
    pub tags: Vec<(String, String)>,
}

impl OsmWay {
    pub fn tag(&self, key: &str) -> Option<&str> {
        tag_of(&self.tags, key)
    }
}

fn tag_of<'a>(tags: &'a [(String, String)], key: &str) -> Option<&'a str> {
    tags.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// Coverage figures for one `highway` value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HighwayStats {
    /// The `highway` tag value exactly as published.
    pub highway: String,
    pub ways: u64,
    /// Great-circle length of the whole extracted ways, buffer included.
    pub length_km: f64,
    /// Length of the parts inside the counties (no buffer).
    pub length_in_counties_km: f64,
    pub with_maxspeed: u64,
    pub with_lanes: u64,
    pub with_oneway: u64,
    pub with_surface: u64,
}

/// What the extract contains, for the "data found" screen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OsmCoverage {
    pub ways: u64,
    pub nodes: u64,
    /// Nodes with at least one tag.
    pub tagged_nodes: u64,
    pub length_km: f64,
    pub length_in_counties_km: f64,
    pub with_maxspeed: u64,
    pub with_lanes: u64,
    pub with_oneway: u64,
    pub with_surface: u64,
    /// One entry per `highway` value, sorted by value.
    pub by_highway: Vec<HighwayStats>,
    /// Kept nodes by `highway` value (traffic signals, crossings, stops).
    pub nodes_by_highway: Vec<(String, u64)>,
    /// Kept nodes by `barrier` value.
    pub nodes_by_barrier: Vec<(String, u64)>,
}

/// Where the extract came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsmSource {
    pub extract_id: String,
    pub extract_name: String,
    /// How the extract was chosen.
    pub extract_method: String,
    /// The `-latest` URL requested.
    pub pbf_url: String,
    /// The dated file it resolved to.
    pub file_url: String,
    /// The data timestamp (the vintage): last OpenStreetMap change included.
    pub data_timestamp_utc: String,
    /// Where the timestamp came from.
    pub timestamp_method: String,
    pub header: PbfHeader,
    pub pbf_size_bytes: u64,
    pub pbf_sha256: String,
    /// True when the file matched Geofabrik's published MD5.
    pub md5_verified: bool,
    pub retrieved_utc: String,
}

/// Unfiltered OpenStreetMap source data for a region: every way with a
/// `highway` tag that has a node in the buffered region, the nodes those ways
/// use, and tagged nodes of interest. Tags are as published; nothing is
/// interpreted or dropped by class.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OsmNetworkData {
    pub source: OsmSource,
    pub region_name: String,
    /// County GEOIDs, sorted.
    pub counties: Vec<String>,
    /// TIGER/Line year of the county polygons used.
    pub boundary_year: u16,
    pub buffer_m: f64,
    /// Sorted by ID: every node an extracted way uses (tagged or not), plus
    /// nodes in the buffered region with a key in [`NODE_TAG_KEYS`].
    pub nodes: Vec<OsmNode>,
    /// Sorted by ID.
    pub ways: Vec<OsmWay>,
    /// Way node references with no node in the extract.
    pub missing_node_refs: u64,
    /// Elements whose tags could not all be decoded as UTF-8 (the undecoded
    /// tags are missing from the element).
    pub undecodable_tag_elements: u64,
    /// Reads of the PBF file needed (2, or 3 when some way nodes lay far
    /// outside the region).
    pub pbf_passes: u32,
    pub coverage: OsmCoverage,
    /// Always [`OSM_ATTRIBUTION`].
    pub attribution: String,
    /// Always [`OSM_LICENSE`].
    pub license: String,
}

impl OsmNetworkData {
    pub fn node(&self, id: i64) -> Option<&OsmNode> {
        self.nodes
            .binary_search_by_key(&id, |n| n.id)
            .ok()
            .map(|i| &self.nodes[i])
    }

    pub fn way(&self, id: i64) -> Option<&OsmWay> {
        self.ways
            .binary_search_by_key(&id, |w| w.id)
            .ok()
            .map(|i| &self.ways[i])
    }

    /// The way's coordinates in order, skipping missing nodes.
    pub fn way_points(&self, w: &OsmWay) -> Vec<LonLat> {
        way_points(&self.nodes, w)
    }

    /// Great-circle length of a way in meters.
    pub fn way_length_m(&self, w: &OsmWay) -> f64 {
        polyline_length_m(&self.way_points(w))
    }
}

fn way_points(nodes: &[OsmNode], w: &OsmWay) -> Vec<LonLat> {
    w.node_ids
        .iter()
        .filter_map(|id| {
            nodes
                .binary_search_by_key(id, |n| n.id)
                .ok()
                .map(|i| nodes[i].lonlat())
        })
        .collect()
}

/// Coverage figures. Sums run in way-ID order, so they are the same on every
/// run and every machine.
pub fn compute_coverage(nodes: &[OsmNode], ways: &[OsmWay], counties: &RegionShape) -> OsmCoverage {
    let mut by: BTreeMap<String, HighwayStats> = BTreeMap::new();
    for w in ways {
        let hw = w.tag("highway").unwrap_or("").to_string();
        let pts = way_points(nodes, w);
        let len = polyline_length_m(&pts);
        let inside = counties.length_inside_m(&pts);
        let s = by.entry(hw.clone()).or_insert_with(|| HighwayStats {
            highway: hw,
            ways: 0,
            length_km: 0.0,
            length_in_counties_km: 0.0,
            with_maxspeed: 0,
            with_lanes: 0,
            with_oneway: 0,
            with_surface: 0,
        });
        s.ways += 1;
        s.length_km += len / 1000.0;
        s.length_in_counties_km += inside / 1000.0;
        s.with_maxspeed += w.tag("maxspeed").is_some() as u64;
        s.with_lanes += w.tag("lanes").is_some() as u64;
        s.with_oneway += w.tag("oneway").is_some() as u64;
        s.with_surface += w.tag("surface").is_some() as u64;
    }
    let by_highway: Vec<HighwayStats> = by.into_values().collect();
    let count = |key: &str| -> Vec<(String, u64)> {
        let mut m: BTreeMap<String, u64> = BTreeMap::new();
        for n in nodes {
            if let Some(v) = n.tag(key) {
                *m.entry(v.to_string()).or_default() += 1;
            }
        }
        m.into_iter().collect()
    };
    OsmCoverage {
        ways: ways.len() as u64,
        nodes: nodes.len() as u64,
        tagged_nodes: nodes.iter().filter(|n| !n.tags.is_empty()).count() as u64,
        length_km: by_highway.iter().map(|s| s.length_km).sum(),
        length_in_counties_km: by_highway.iter().map(|s| s.length_in_counties_km).sum(),
        with_maxspeed: by_highway.iter().map(|s| s.with_maxspeed).sum(),
        with_lanes: by_highway.iter().map(|s| s.with_lanes).sum(),
        with_oneway: by_highway.iter().map(|s| s.with_oneway).sum(),
        with_surface: by_highway.iter().map(|s| s.with_surface).sum(),
        by_highway,
        nodes_by_highway: count("highway"),
        nodes_by_barrier: count("barrier"),
    }
}

/// Nodes and ways read from a PBF for a buffered region.
#[derive(Clone, Debug, PartialEq)]
pub struct PbfExtract {
    pub nodes: Vec<OsmNode>,
    pub ways: Vec<OsmWay>,
    pub missing_node_refs: u64,
    pub undecodable_tag_elements: u64,
    pub passes: u32,
}

/// Merges two partial results from parallel block decoding. Order does not
/// matter: everything is sorted by ID afterwards.
fn merge<T>(mut a: Vec<T>, mut b: Vec<T>) -> Vec<T> {
    if a.len() < b.len() {
        std::mem::swap(&mut a, &mut b);
    }
    a.extend(b);
    a
}

/// A node read from the file, with a flag for tags lost to bad UTF-8.
struct NodeRead {
    node: OsmNode,
    bad_tags: bool,
}

fn collect_tags<'a>(
    tags: impl Iterator<Item = (&'a str, &'a str)>,
    raw: usize,
) -> (Vec<(String, String)>, bool) {
    let v: Vec<(String, String)> = tags.map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let bad = v.len() != raw;
    (v, bad)
}

/// Reads one node element, or `None` for other elements.
fn node_of(el: &Element<'_>) -> Option<(i64, Option<i32>, i32, i32)> {
    match el {
        Element::DenseNode(n) => Some((
            n.id(),
            n.info().map(|i| i.version()),
            n.decimicro_lat(),
            n.decimicro_lon(),
        )),
        Element::Node(n) => Some((
            n.id(),
            n.info().version(),
            n.decimicro_lat(),
            n.decimicro_lon(),
        )),
        _ => None,
    }
}

fn node_tags(el: &Element<'_>) -> (Vec<(String, String)>, bool) {
    match el {
        Element::DenseNode(n) => collect_tags(n.tags(), n.raw_tags().len()),
        Element::Node(n) => collect_tags(n.tags(), n.raw_tags().len()),
        _ => (Vec::new(), false),
    }
}

fn sort_dedup_nodes(mut v: Vec<NodeRead>) -> (Vec<OsmNode>, u64) {
    v.sort_by_key(|n| n.node.id);
    v.dedup_by_key(|n| n.node.id);
    let bad = v.iter().filter(|n| n.bad_tags).count() as u64;
    (v.into_iter().map(|n| n.node).collect(), bad)
}

/// Reads a PBF file and keeps what a network builder needs for the buffered
/// region. The file is read in parallel by block; results are sorted by ID,
/// so they do not depend on thread timing.
///
/// 1. Nodes: those in the buffered region are marked; those within 20 km
///    beyond it are remembered too.
/// 2. Ways: every way with a `highway` tag and at least one marked node.
/// 3. Nodes again, only if an extracted way uses a node not yet seen.
pub fn extract_from_pbf(
    path: &Path,
    region: &RegionShape,
    cancel: &CancelFlag,
) -> Result<PbfExtract> {
    let near = region.buffered_bbox().expanded_m(NEAR_MARGIN_M);

    // Pass 1: nodes.
    let reader = ElementReader::from_path(path).map_err(|e| pbf_err(path, e))?;
    let found: Vec<NodeRead> = reader
        .par_map_reduce(
            |el| {
                if cancel.is_cancelled() {
                    return Vec::new();
                }
                let Some((id, version, lat_e7, lon_e7)) = node_of(&el) else {
                    return Vec::new();
                };
                let p = LonLat {
                    lon: lon_e7 as f64 * 1e-7,
                    lat: lat_e7 as f64 * 1e-7,
                };
                if !near.contains(p) {
                    return Vec::new();
                }
                let (tags, bad_tags) = node_tags(&el);
                vec![NodeRead {
                    node: OsmNode {
                        id,
                        version,
                        lat_e7,
                        lon_e7,
                        in_region: region.contains(p),
                        tags,
                    },
                    bad_tags,
                }]
            },
            Vec::new,
            merge,
        )
        .map_err(|e| pbf_err(path, e))?;
    if cancel.is_cancelled() {
        return Err(DataError::Cancelled);
    }
    let (near_nodes, mut bad_tags) = sort_dedup_nodes(found);
    let inside: Vec<i64> = near_nodes
        .iter()
        .filter(|n| n.in_region)
        .map(|n| n.id)
        .collect();

    // Pass 2: ways.
    let reader = ElementReader::from_path(path).map_err(|e| pbf_err(path, e))?;
    let ways: Vec<(OsmWay, bool)> = reader
        .par_map_reduce(
            |el| {
                if cancel.is_cancelled() {
                    return Vec::new();
                }
                let Element::Way(w) = el else {
                    return Vec::new();
                };
                if !w.tags().any(|(k, _)| k == "highway") {
                    return Vec::new();
                }
                if !w.refs().any(|r| inside.binary_search(&r).is_ok()) {
                    return Vec::new();
                }
                let (tags, bad) = collect_tags(w.tags(), w.raw_tags().len());
                vec![(
                    OsmWay {
                        id: w.id(),
                        version: w.info().version(),
                        node_ids: w.refs().collect(),
                        tags,
                    },
                    bad,
                )]
            },
            Vec::new,
            merge,
        )
        .map_err(|e| pbf_err(path, e))?;
    if cancel.is_cancelled() {
        return Err(DataError::Cancelled);
    }
    let mut ways = ways;
    ways.sort_by_key(|(w, _)| w.id);
    ways.dedup_by_key(|(w, _)| w.id);
    bad_tags += ways.iter().filter(|(_, b)| *b).count() as u64;
    let ways: Vec<OsmWay> = ways.into_iter().map(|(w, _)| w).collect();

    // Node IDs the ways use.
    let mut used: Vec<i64> = ways
        .iter()
        .flat_map(|w| w.node_ids.iter().copied())
        .collect();
    used.sort_unstable();
    used.dedup();
    let have = |id: &i64| near_nodes.binary_search_by_key(id, |n| n.id).is_ok();
    let need: Vec<i64> = used.iter().copied().filter(|id| !have(id)).collect();

    // Pass 3, only when needed.
    let mut passes = 2;
    let mut far: Vec<OsmNode> = Vec::new();
    if !need.is_empty() {
        passes = 3;
        let reader = ElementReader::from_path(path).map_err(|e| pbf_err(path, e))?;
        let got: Vec<NodeRead> = reader
            .par_map_reduce(
                |el| {
                    if cancel.is_cancelled() {
                        return Vec::new();
                    }
                    let Some((id, version, lat_e7, lon_e7)) = node_of(&el) else {
                        return Vec::new();
                    };
                    if need.binary_search(&id).is_err() {
                        return Vec::new();
                    }
                    let (tags, bad_tags) = node_tags(&el);
                    let p = LonLat {
                        lon: lon_e7 as f64 * 1e-7,
                        lat: lat_e7 as f64 * 1e-7,
                    };
                    vec![NodeRead {
                        node: OsmNode {
                            id,
                            version,
                            lat_e7,
                            lon_e7,
                            in_region: region.contains(p),
                            tags,
                        },
                        bad_tags,
                    }]
                },
                Vec::new,
                merge,
            )
            .map_err(|e| pbf_err(path, e))?;
        if cancel.is_cancelled() {
            return Err(DataError::Cancelled);
        }
        let (f, b) = sort_dedup_nodes(got);
        far = f;
        bad_tags += b;
    }
    let missing = need
        .iter()
        .filter(|id| far.binary_search_by_key(*id, |n| n.id).is_err())
        .count() as u64;
    // Count each missing reference, not each missing node.
    let missing_refs = if missing == 0 {
        0
    } else {
        let gone: Vec<i64> = need
            .iter()
            .copied()
            .filter(|id| far.binary_search_by_key(id, |n| n.id).is_err())
            .collect();
        ways.iter()
            .flat_map(|w| w.node_ids.iter())
            .filter(|id| gone.binary_search(id).is_ok())
            .count() as u64
    };

    // Keep used nodes, plus tagged nodes of interest in the region.
    let keep_alone = |n: &OsmNode| {
        n.in_region
            && n.tags
                .iter()
                .any(|(k, _)| NODE_TAG_KEYS.contains(&k.as_str()))
    };
    let mut nodes: Vec<OsmNode> = near_nodes
        .into_iter()
        .filter(|n| used.binary_search(&n.id).is_ok() || keep_alone(n))
        .chain(far)
        .collect();
    nodes.sort_by_key(|n| n.id);
    Ok(PbfExtract {
        nodes,
        ways,
        missing_node_refs: missing_refs,
        undecodable_tag_elements: bad_tags,
        passes,
    })
}

// ------------------------------------------------------------- file format

fn put_uv(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_sv(out: &mut Vec<u8>, v: i64) {
    put_uv(out, ((v << 1) ^ (v >> 63)) as u64);
}

fn put_version(out: &mut Vec<u8>, v: Option<i32>) {
    match v {
        None => put_uv(out, 0),
        Some(x) => put_uv(out, (((x as i64) << 1) ^ ((x as i64) >> 63)) as u64 + 1),
    }
}

struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Rd<'a> {
    fn err(&self, m: &str) -> DataError {
        DataError::parse(
            "cached OpenStreetMap region file",
            format!("{m} at byte {}", self.i),
        )
    }
    fn uv(&mut self) -> Result<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let &b = self
                .b
                .get(self.i)
                .ok_or_else(|| self.err("unexpected end"))?;
            self.i += 1;
            if shift > 63 {
                return Err(self.err("a number is too long"));
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
        }
    }
    fn sv(&mut self) -> Result<i64> {
        let u = self.uv()?;
        Ok(((u >> 1) as i64) ^ -((u & 1) as i64))
    }
    fn version(&mut self) -> Result<Option<i32>> {
        let u = self.uv()?;
        if u == 0 {
            return Ok(None);
        }
        let z = u - 1;
        let v = ((z >> 1) as i64) ^ -((z & 1) as i64);
        i32::try_from(v)
            .map(Some)
            .map_err(|_| self.err("a version is out of range"))
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.i.checked_add(n).filter(|&e| e <= self.b.len());
        let end = end.ok_or_else(|| self.err("unexpected end"))?;
        let s = &self.b[self.i..end];
        self.i = end;
        Ok(s)
    }
    fn count(&mut self) -> Result<usize> {
        let n = self.uv()?;
        // Every counted item takes at least one byte.
        if n > (self.b.len() - self.i) as u64 {
            return Err(self.err("a count is larger than the file"));
        }
        Ok(n as usize)
    }
}

#[derive(Serialize, Deserialize)]
struct FileHeader {
    format_version: u32,
    source: OsmSource,
    region_name: String,
    counties: Vec<String>,
    boundary_year: u16,
    buffer_m: f64,
    missing_node_refs: u64,
    undecodable_tag_elements: u64,
    pbf_passes: u32,
    coverage: OsmCoverage,
    attribution: String,
    license: String,
    node_count: u64,
    way_count: u64,
    /// Neighboring extracts read into the file ([`neighbor_candidates`]).
    /// Absent in files written before neighbors were read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    neighbors: Vec<NeighborStamp>,
}

/// Writes the cached region file.
///
/// Layout, version 1:
///
/// - 8 bytes `TMOSMREG`, then the format version as a 4-byte little-endian
///   unsigned integer.
/// - A gzip stream (RFC 1952) holding, in order, with every integer an
///   unsigned LEB128 varint and every signed integer zigzag-encoded first:
///   1. Header: length, then UTF-8 JSON with the PBF's provenance
///      ([`OsmSource`]), the region, the buffer, counts, and the coverage.
///   2. String table: count, then each string as length and UTF-8 bytes.
///      Every tag key and value is stored once, sorted.
///   3. Nodes in ID order: count, then for each the ID as a signed delta from
///      the previous node's ID, the version (0 for none, else zigzag + 1),
///      latitude and longitude in 1e-7 degree as signed deltas from the
///      previous node, a flag byte (bit 0: in the buffered region), the tag
///      count, and each tag as two string-table indexes.
///   4. Ways in ID order: count, then for each the ID as a signed delta, the
///      version, the node count, each node ID as a signed delta from the
///      previous node ID written (carried across ways), and the tags.
///   5. The four bytes `END!`.
pub fn encode_region_file(d: &OsmNetworkData) -> Vec<u8> {
    encode_region_file_with(d, &[])
}

/// [`encode_region_file`], naming the neighboring extracts read.
fn encode_region_file_with(d: &OsmNetworkData, neighbors: &[NeighborStamp]) -> Vec<u8> {
    let header = FileHeader {
        format_version: OSM_REGION_FORMAT_VERSION,
        source: d.source.clone(),
        region_name: d.region_name.clone(),
        counties: d.counties.clone(),
        boundary_year: d.boundary_year,
        buffer_m: d.buffer_m,
        missing_node_refs: d.missing_node_refs,
        undecodable_tag_elements: d.undecodable_tag_elements,
        pbf_passes: d.pbf_passes,
        coverage: d.coverage.clone(),
        attribution: d.attribution.clone(),
        license: d.license.clone(),
        node_count: d.nodes.len() as u64,
        way_count: d.ways.len() as u64,
        neighbors: neighbors.to_vec(),
    };
    let mut body = Vec::new();
    let json = serde_json::to_vec(&header).expect("header serializes");
    put_uv(&mut body, json.len() as u64);
    body.extend_from_slice(&json);

    let mut strings: Vec<&str> = d
        .nodes
        .iter()
        .flat_map(|n| n.tags.iter())
        .chain(d.ways.iter().flat_map(|w| w.tags.iter()))
        .flat_map(|(k, v)| [k.as_str(), v.as_str()])
        .collect();
    strings.sort_unstable();
    strings.dedup();
    put_uv(&mut body, strings.len() as u64);
    for s in &strings {
        put_uv(&mut body, s.len() as u64);
        body.extend_from_slice(s.as_bytes());
    }
    let idx = |s: &str| strings.binary_search(&s).expect("string is in the table") as u64;
    let put_tags = |body: &mut Vec<u8>, tags: &[(String, String)]| {
        put_uv(body, tags.len() as u64);
        for (k, v) in tags {
            put_uv(body, idx(k));
            put_uv(body, idx(v));
        }
    };

    put_uv(&mut body, d.nodes.len() as u64);
    let (mut pid, mut plat, mut plon) = (0i64, 0i64, 0i64);
    for n in &d.nodes {
        put_sv(&mut body, n.id - pid);
        put_version(&mut body, n.version);
        put_sv(&mut body, n.lat_e7 as i64 - plat);
        put_sv(&mut body, n.lon_e7 as i64 - plon);
        body.push(n.in_region as u8);
        put_tags(&mut body, &n.tags);
        (pid, plat, plon) = (n.id, n.lat_e7 as i64, n.lon_e7 as i64);
    }
    put_uv(&mut body, d.ways.len() as u64);
    let (mut pw, mut pr) = (0i64, 0i64);
    for w in &d.ways {
        put_sv(&mut body, w.id - pw);
        put_version(&mut body, w.version);
        put_uv(&mut body, w.node_ids.len() as u64);
        for &r in &w.node_ids {
            put_sv(&mut body, r - pr);
            pr = r;
        }
        put_tags(&mut body, &w.tags);
        pw = w.id;
    }
    body.extend_from_slice(b"END!");

    let mut out = Vec::with_capacity(body.len() / 3 + 16);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&OSM_REGION_FORMAT_VERSION.to_le_bytes());
    let mut gz = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    gz.write_all(&body).expect("writing to memory");
    gz.finish().expect("writing to memory")
}

/// Reads a cached region file written by [`encode_region_file`]. A file with
/// another format version is reported as such, so the caller can rebuild it.
pub fn decode_region_file(bytes: &[u8]) -> Result<OsmNetworkData> {
    decode_region_file_with(bytes).map(|(d, _)| d)
}

/// [`decode_region_file`], with the neighboring extracts the file names.
fn decode_region_file_with(bytes: &[u8]) -> Result<(OsmNetworkData, Vec<NeighborStamp>)> {
    let file = "cached OpenStreetMap region file";
    if bytes.len() < 12 || &bytes[..8] != MAGIC {
        return Err(DataError::parse(
            file,
            "not a region file (wrong signature)",
        ));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != OSM_REGION_FORMAT_VERSION {
        return Err(DataError::parse(
            file,
            format!(
                "format version {version}; this program reads version {OSM_REGION_FORMAT_VERSION}"
            ),
        ));
    }
    let mut body = Vec::new();
    flate2::read::GzDecoder::new(&bytes[12..])
        .read_to_end(&mut body)
        .map_err(|e| DataError::parse(file, format!("the compressed body is damaged: {e}")))?;
    let mut r = Rd { b: &body, i: 0 };
    let hlen = r.count()?;
    let header: FileHeader = serde_json::from_slice(r.bytes(hlen)?)
        .map_err(|e| DataError::parse(file, format!("header: {e}")))?;
    let ns = r.count()?;
    let mut strings = Vec::with_capacity(ns);
    for _ in 0..ns {
        let n = r.count()?;
        let s = std::str::from_utf8(r.bytes(n)?).map_err(|_| r.err("a string is not UTF-8"))?;
        strings.push(s.to_string());
    }
    let tags = |r: &mut Rd<'_>| -> Result<Vec<(String, String)>> {
        let n = r.count()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            let (k, val) = (r.uv()? as usize, r.uv()? as usize);
            let (Some(k), Some(val)) = (strings.get(k), strings.get(val)) else {
                return Err(r.err("a tag points past the string table"));
            };
            v.push((k.clone(), val.clone()));
        }
        Ok(v)
    };
    let nn = r.count()?;
    let mut nodes = Vec::with_capacity(nn);
    let (mut pid, mut plat, mut plon) = (0i64, 0i64, 0i64);
    for _ in 0..nn {
        let id = pid + r.sv()?;
        let version = r.version()?;
        let lat = plat + r.sv()?;
        let lon = plon + r.sv()?;
        let flag = r.bytes(1)?[0];
        let t = tags(&mut r)?;
        let lat_e7 = i32::try_from(lat).map_err(|_| r.err("a latitude is out of range"))?;
        let lon_e7 = i32::try_from(lon).map_err(|_| r.err("a longitude is out of range"))?;
        nodes.push(OsmNode {
            id,
            version,
            lat_e7,
            lon_e7,
            in_region: flag & 1 == 1,
            tags: t,
        });
        (pid, plat, plon) = (id, lat, lon);
    }
    let nw = r.count()?;
    let mut ways = Vec::with_capacity(nw);
    let (mut pw, mut pr) = (0i64, 0i64);
    for _ in 0..nw {
        let id = pw + r.sv()?;
        let version = r.version()?;
        let nr = r.count()?;
        let mut node_ids = Vec::with_capacity(nr);
        for _ in 0..nr {
            pr += r.sv()?;
            node_ids.push(pr);
        }
        let t = tags(&mut r)?;
        ways.push(OsmWay {
            id,
            version,
            node_ids,
            tags: t,
        });
        pw = id;
    }
    if r.bytes(4)? != b"END!" || r.i != body.len() {
        return Err(r.err("the file does not end where expected"));
    }
    if nodes.len() as u64 != header.node_count || ways.len() as u64 != header.way_count {
        return Err(DataError::parse(
            file,
            "node or way count differs from the header",
        ));
    }
    let d = OsmNetworkData {
        source: header.source,
        region_name: header.region_name,
        counties: header.counties,
        boundary_year: header.boundary_year,
        buffer_m: header.buffer_m,
        nodes,
        ways,
        missing_node_refs: header.missing_node_refs,
        undecodable_tag_elements: header.undecodable_tag_elements,
        pbf_passes: header.pbf_passes,
        coverage: header.coverage,
        attribution: header.attribution,
        license: header.license,
    };
    Ok((d, header.neighbors))
}

// ------------------------------------------------------------- session

pub(crate) fn slug(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn last_segment(url: &str) -> String {
    url.rsplit('/').next().unwrap_or(url).to_string()
}

fn km(x: f64) -> String {
    format!("{x:.1}")
}

// ------------------------------------------------------- park-and-ride lots

/// The tags that make a park-and-ride lot: `amenity=parking` with a
/// `park_ride` value other than `no` (OpenStreetMap wiki, Key:park_ride:
/// "yes", or the mode served such as "bus" or "train", read 2026-11-16).
pub const PARK_RIDE_RULE: &str = "amenity=parking with park_ride set to any value but \"no\"";

/// A park-and-ride lot mapped in OpenStreetMap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OsmParkRideLot {
    /// `node` or `way`.
    pub osm_type: String,
    pub osm_id: i64,
    /// The `name` tag, or empty.
    pub name: String,
    /// The node, or the mean of a way's distinct nodes.
    pub lon: f64,
    pub lat: f64,
    /// The `capacity` tag, when it is a whole number.
    pub capacity: Option<u32>,
    /// The `park_ride` value as published.
    pub park_ride: String,
}

/// Park-and-ride lots read from an extract.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OsmParkRide {
    /// Sorted by type, then ID.
    pub lots: Vec<OsmParkRideLot>,
    /// Lots mapped as multipolygon relations, which are not read.
    pub relations_skipped: u64,
    /// Ways with a node missing from the extract (left out).
    pub incomplete_ways: u64,
    /// The extract read, with its data timestamp and checksum.
    pub source: OsmSource,
    pub rule: String,
}

fn is_park_ride(tags: &[(String, String)]) -> Option<String> {
    let amenity = tag_of(tags, "amenity")?;
    let pr = tag_of(tags, "park_ride")?.trim();
    (amenity == "parking" && !pr.is_empty() && !pr.eq_ignore_ascii_case("no"))
        .then(|| pr.to_string())
}

fn lot_of(osm_type: &str, id: i64, tags: &[(String, String)], p: LonLat) -> OsmParkRideLot {
    OsmParkRideLot {
        osm_type: osm_type.into(),
        osm_id: id,
        name: tag_of(tags, "name").unwrap_or("").trim().to_string(),
        lon: p.lon,
        lat: p.lat,
        capacity: tag_of(tags, "capacity").and_then(|c| c.trim().parse().ok()),
        park_ride: is_park_ride(tags).unwrap_or_default(),
    }
}

/// What the first pass over the file finds: lot nodes, lot ways (ID, node
/// IDs, tags), and lot relations counted.
type LotPass = (
    Vec<OsmParkRideLot>,
    Vec<(i64, Vec<i64>, Vec<(String, String)>)>,
    u64,
);

/// Reads the park-and-ride lots ([`PARK_RIDE_RULE`]) inside `area` from a
/// PBF file, in two passes (lots, then the nodes of lot ways). Returns the
/// lots sorted by type and ID, the multipolygon relations skipped, and the
/// ways left out for a missing node.
pub fn park_and_ride_from_pbf(
    path: &Path,
    area: &RegionShape,
    cancel: &CancelFlag,
) -> Result<(Vec<OsmParkRideLot>, u64, u64)> {
    let empty = || -> LotPass { (Vec::new(), Vec::new(), 0) };
    let reader = ElementReader::from_path(path).map_err(|e| pbf_err(path, e))?;
    let (mut lots, mut ways, relations): LotPass = reader
        .par_map_reduce(
            |el| -> LotPass {
                if cancel.is_cancelled() {
                    return empty();
                }
                match &el {
                    Element::Way(w) => {
                        let (tags, _) = collect_tags(w.tags(), w.raw_tags().len());
                        if is_park_ride(&tags).is_some() {
                            return (Vec::new(), vec![(w.id(), w.refs().collect(), tags)], 0);
                        }
                        empty()
                    }
                    Element::Relation(r) => {
                        let (tags, _) = collect_tags(r.tags(), r.raw_tags().len());
                        (
                            Vec::new(),
                            Vec::new(),
                            u64::from(is_park_ride(&tags).is_some()),
                        )
                    }
                    _ => {
                        let Some((id, _, lat, lon)) = node_of(&el) else {
                            return empty();
                        };
                        let (tags, _) = node_tags(&el);
                        if is_park_ride(&tags).is_none() {
                            return empty();
                        }
                        let p = LonLat {
                            lon: lon as f64 * 1e-7,
                            lat: lat as f64 * 1e-7,
                        };
                        if !area.contains(p) {
                            return empty();
                        }
                        (vec![lot_of("node", id, &tags, p)], Vec::new(), 0)
                    }
                }
            },
            empty,
            |a, b| (merge(a.0, b.0), merge(a.1, b.1), a.2 + b.2),
        )
        .map_err(|e| pbf_err(path, e))?;
    if cancel.is_cancelled() {
        return Err(DataError::Cancelled);
    }
    ways.sort_by_key(|w| w.0);
    ways.dedup_by_key(|w| w.0);
    let mut want: Vec<i64> = ways.iter().flat_map(|w| w.1.iter().copied()).collect();
    want.sort_unstable();
    want.dedup();
    let mut coords: Vec<(i64, i32, i32)> = Vec::new();
    if !want.is_empty() {
        let reader = ElementReader::from_path(path).map_err(|e| pbf_err(path, e))?;
        coords = reader
            .par_map_reduce(
                |el| match node_of(&el) {
                    Some((id, _, lat, lon)) if want.binary_search(&id).is_ok() => {
                        vec![(id, lat, lon)]
                    }
                    _ => Vec::new(),
                },
                Vec::new,
                merge,
            )
            .map_err(|e| pbf_err(path, e))?;
        coords.sort_unstable();
        coords.dedup_by_key(|c| c.0);
    }
    let mut incomplete = 0u64;
    for (id, refs, tags) in &ways {
        let mut ids = refs.clone();
        if ids.len() > 1 && ids.first() == ids.last() {
            ids.pop();
        }
        ids.sort_unstable();
        ids.dedup();
        let pts: Option<Vec<(i32, i32)>> = ids
            .iter()
            .map(|n| {
                coords
                    .binary_search_by_key(n, |c| c.0)
                    .ok()
                    .map(|i| (coords[i].1, coords[i].2))
            })
            .collect();
        let Some(pts) = pts.filter(|p| !p.is_empty()) else {
            incomplete += 1;
            continue;
        };
        // Mean of the nodes, summed in node ID order.
        let k = pts.len() as f64;
        let lat = pts.iter().map(|p| p.0 as f64 * 1e-7).sum::<f64>() / k;
        let lon = pts.iter().map(|p| p.1 as f64 * 1e-7).sum::<f64>() / k;
        let p = LonLat { lon, lat };
        if area.contains(p) {
            lots.push(lot_of("way", *id, tags, p));
        }
    }
    lots.sort_by(|a, b| a.osm_type.cmp(&b.osm_type).then(a.osm_id.cmp(&b.osm_id)));
    lots.dedup_by(|a, b| a.osm_type == b.osm_type && a.osm_id == b.osm_id);
    Ok((lots, relations, incomplete))
}

impl DataSession {
    /// OpenStreetMap source data for a region's road, walk, and bicycle
    /// network, using the region's TIGER/Line county polygons (newest year).
    pub fn osm_network(&mut self, region: &Region, opts: &OsmOptions) -> Result<OsmNetworkData> {
        let counties = self.tiger_boundaries(TigerLayer::County, region, YearChoice::Latest)?;
        self.osm_network_in(region, &counties, opts)
    }

    /// As [`DataSession::osm_network`], with county polygons supplied.
    pub fn osm_network_in(
        &mut self,
        region: &Region,
        counties: &Boundaries,
        opts: &OsmOptions,
    ) -> Result<OsmNetworkData> {
        if counties.features.is_empty() {
            return Err(DataError::Invalid(format!(
                "no county polygons were supplied for {}",
                region.name
            )));
        }
        let geoids: Vec<String> = counties.features.iter().map(|f| f.geoid.clone()).collect();
        let polygon = RegionShape::from_boundaries(counties, 0.0)?;
        let buffered = RegionShape::from_boundaries(counties, opts.buffer_m)?;

        let plan = self.geofabrik_extract_for(counties, &polygon, opts.extract_id.as_deref())?;
        let extract = &plan.primary;
        let (mut source, path, required_files) = self.required_geofabrik_files(&plan, opts)?;
        let ts = source.data_timestamp_utc.clone();
        let ds_id = format!("osm-geofabrik-{}", slug(&extract.id));

        // Gaps the planner should see.
        // The notice states the extract's own timestamp, not its age, so the
        // same cached extract gives the same notice on any day.
        if age_days(&ts).is_some() {
            self.add_notice(
                &ds_id,
                Severity::Info,
                format!(
                    "The OpenStreetMap extract ({}) includes edits up to {ts}.",
                    extract.name
                ),
            );
        }
        // Optional buffer coverage starts outside the union of required files.
        let required_shapes = plan.shapes()?;
        let candidates: Vec<GeofabrikExtract> =
            neighbors_outside(&plan.catalog, &required_shapes, &polygon, opts.buffer_m)
                .into_iter()
                .cloned()
                .collect();
        let mut required_stamps = plan
            .additional
            .iter()
            .zip(&required_files)
            .map(|(e, f)| NeighborStamp {
                extract_id: e.id.clone(),
                pbf_sha256: f.sha256.clone(),
            })
            .collect::<Vec<_>>();

        // The cached region file, keyed by counties, boundary year, and
        // buffer, and, where the buffer reaches beyond the extract, by the
        // neighbor rule and the extracts that cover the rest. A region whose
        // buffer lies inside its extract keeps the key it always had.
        let mut key = format!("{}|{}|{}", geoids.join(","), counties.year, opts.buffer_m);
        if !plan.additional.is_empty() {
            let ids: Vec<&str> = plan.additional.iter().map(|e| e.id.as_str()).collect();
            key.push_str(&format!("|required 1: {}", ids.join(",")));
        }
        if !candidates.is_empty() {
            let ids: Vec<&str> = candidates.iter().map(|c| c.id.as_str()).collect();
            key.push_str(&format!("|neighbors {NEIGHBOR_RULE}: {}", ids.join(",")));
        }
        let h = crate::sha256::sha256_hex(key.as_bytes());
        let buf_label = format!("{}", opts.buffer_m.round() as i64);
        let spec = FileSpec {
            dataset_id: "osm-region".into(),
            file_name: format!("{}_{}_b{buf_label}m.tmosm", slug(&extract.id), &h[..16]),
            url: source.file_url.clone(),
            with_key: false,
            expect: Expect::Data,
            label: format!("OpenStreetMap network data for {}", region.name),
            meta: DatasetMeta {
                title: format!(
                    "OpenStreetMap ways with a highway tag, and their nodes, for {} plus {} m",
                    region.name, buf_label
                ),
                publisher: GEOFABRIK_PUBLISHER.into(),
                license: OSM_LICENSE.into(),
                attribution: OSM_ATTRIBUTION.into(),
                vintage: stamp_of(&ts),
                vintage_method: format!(
                    "same data timestamp as the extract it was read from ({ts})"
                ),
            },
            checksum: None,
        };
        if self.cached(&spec).is_some() {
            let files = self.ensure_files(std::slice::from_ref(&spec))?;
            let bytes =
                std::fs::read(&files[0].path).map_err(|e| DataError::io(&files[0].path, &e))?;
            match decode_region_file_with(&bytes) {
                Ok((d, stamps))
                    if d.source.pbf_sha256 == source.pbf_sha256
                        && d.counties == geoids
                        && stamps.starts_with(&required_stamps) =>
                {
                    // Required file IDs and hashes have already matched. Check
                    // only the optional buffer sources against current candidates.
                    let stamps = &stamps[required_stamps.len()..];
                    let named: Option<Vec<GeofabrikExtract>> = stamps
                        .iter()
                        .map(|s| candidates.iter().find(|e| e.id == s.extract_id).cloned())
                        .collect();
                    let same = match &named {
                        Some(list) => {
                            let got = self.neighbor_pbfs(list, opts)?;
                            got.iter()
                                .zip(stamps)
                                .all(|(g, s)| g.sha256 == s.pbf_sha256)
                        }
                        None => false,
                    };
                    if same {
                        let read: Vec<GeofabrikExtract> = named.unwrap_or_default();
                        self.buffer_notices(
                            &ds_id,
                            &plan,
                            &polygon,
                            opts.buffer_m,
                            &candidates,
                            &read,
                        );
                        self.region_notices(&d, &ds_id);
                        return Ok(d);
                    }
                    self.add_notice(
                        "osm-region",
                        Severity::Info,
                        "The cached network file was built from other neighboring extracts and \
                         was rebuilt."
                            .into(),
                    );
                }
                Ok(_) => self.add_notice(
                    "osm-region",
                    Severity::Info,
                    "The cached network file was built from a different extract and was rebuilt."
                        .into(),
                ),
                Err(e) => self.add_notice(
                    "osm-region",
                    Severity::Info,
                    format!("The cached network file could not be read ({e}) and was rebuilt."),
                ),
            }
        }

        let cancel = self.cancel_flag();
        let mut own = extract_from_pbf(&path, &buffered, &cancel)?;
        if !required_files.is_empty() {
            let more = required_files
                .iter()
                .map(|f| extract_from_pbf(&f.path, &buffered, &cancel))
                .collect::<Result<Vec<_>>>()?;
            own = join_extracts(own, more);
        }
        // A road in any required file can lead into a neighboring extract.
        let mut reached: Vec<GeofabrikExtract> = Vec::new();
        for c in &candidates {
            if road_enters(&own.nodes, &own.ways, &extract_shape(c)?) {
                reached.push(c.clone());
            }
        }
        let files = self.neighbor_pbfs(&reached, opts)?;
        let mut more = Vec::new();
        let mut read_from = Vec::new();
        for (e, f) in reached.iter().zip(&files) {
            more.push(extract_from_pbf(&f.path, &buffered, &cancel)?);
            required_stamps.push(NeighborStamp {
                extract_id: e.id.clone(),
                pbf_sha256: f.sha256.clone(),
            });
            read_from.push(format!(
                "{} (edits up to {}, SHA-256 {})",
                e.name, f.vintage, f.sha256
            ));
        }
        if !read_from.is_empty() {
            source.extract_method = format!(
                "{}; roads in the buffer beyond it also from {}, because roads in this extract \
                 cross into them",
                source.extract_method,
                read_from.join(", ")
            );
        }
        let x = if more.is_empty() {
            own
        } else {
            join_extracts(own, more)
        };
        self.buffer_notices(
            &ds_id,
            &plan,
            &polygon,
            opts.buffer_m,
            &candidates,
            &reached,
        );
        let coverage = compute_coverage(&x.nodes, &x.ways, &polygon);
        let data = OsmNetworkData {
            source,
            region_name: region.name.clone(),
            counties: geoids,
            boundary_year: counties.year,
            buffer_m: opts.buffer_m,
            nodes: x.nodes,
            ways: x.ways,
            missing_node_refs: x.missing_node_refs,
            undecodable_tag_elements: x.undecodable_tag_elements,
            pbf_passes: x.passes,
            coverage,
            attribution: OSM_ATTRIBUTION.into(),
            license: OSM_LICENSE.into(),
        };
        let bytes = encode_region_file_with(&data, &required_stamps);
        let note = format!(
            "{} ways and {} nodes; {} km of ways in total, {} km inside the counties; read in {} \
             pass(es) over the PBF",
            data.coverage.ways,
            data.coverage.nodes,
            km(data.coverage.length_km),
            km(data.coverage.length_in_counties_km),
            data.pbf_passes
        );
        let required = if plan.additional.is_empty() {
            String::new()
        } else {
            format!(
                ". Required extracts in precedence order are {}",
                plan.names()
            )
        };
        let also = if reached.is_empty() {
            String::new()
        } else {
            let names: Vec<&str> = reached.iter().map(|e| e.name.as_str()).collect();
            format!(
                "; the same was read from the neighboring extract(s) {}, which roads in the \
                 region's extract cross into, and an element in more than one extract is kept as \
                 the region's extract has it",
                names.join(", ")
            )
        };
        self.store_extract(
            &spec,
            &bytes,
            ExtractSource {
                source_url: data.source.file_url.clone(),
                source_size_bytes: data.source.pbf_size_bytes,
                source_last_modified: None,
                byte_ranges: Vec::new(),
                method: format!(
                    "the whole PBF was read; kept every way with a highway tag that has a node \
                     inside the region's {} TIGER/Line county polygon(s) or within {buf_label} m \
                     of them, the nodes those ways use, and tagged nodes in that area with a key \
                     among: {}{required}{also}",
                    counties.year,
                    NODE_TAG_KEYS.join(", ")
                ),
            },
            vec![note],
        )?;
        self.region_notices(&data, &ds_id);
        Ok(data)
    }

    /// The PBF files of neighboring extracts, in the order given, from the
    /// cache or downloaded. Offline, every missing file is named at once.
    fn neighbor_pbfs(
        &mut self,
        extracts: &[GeofabrikExtract],
        opts: &OsmOptions,
    ) -> Result<Vec<NeighborPbf>> {
        let mut out = Vec::new();
        let mut errs = Vec::new();
        for e in extracts {
            let ds = format!("osm-geofabrik-{}", slug(&e.id));
            match self.geofabrik_pbf(e, &ds, opts) {
                Ok((f, _, ts, _, _)) => {
                    if age_days(&ts).is_some() {
                        self.add_notice(
                            &ds,
                            Severity::Info,
                            format!(
                                "The OpenStreetMap extract ({}) includes edits up to {ts}.",
                                e.name
                            ),
                        );
                    }
                    out.push(NeighborPbf {
                        path: f.path.clone(),
                        sha256: f.record.sha256.clone(),
                        vintage: ts,
                    });
                }
                Err(e @ DataError::MissingFromCache { .. }) => errs.push(e),
                Err(e) => return Err(e),
            }
        }
        crate::hpms::merge_missing(errs)?;
        Ok(out)
    }

    /// What the planner should know about the buffer beyond the region's
    /// extract: which neighbors were read, and what is still missing.
    fn buffer_notices(
        &mut self,
        ds_id: &str,
        plan: &ExtractPlan,
        polygon: &RegionShape,
        buffer_m: f64,
        candidates: &[GeofabrikExtract],
        read: &[GeofabrikExtract],
    ) {
        let Ok(shapes) = plan.shapes() else {
            return;
        };
        let name = plan.names();
        let pts = buffer_test_points(polygon, buffer_m);
        let n = pts.len();
        let outside: Vec<LonLat> = pts
            .into_iter()
            .filter(|p| !shapes.iter().any(|s| s.in_polygon(*p)))
            .collect();
        if outside.is_empty() {
            return;
        }
        let read_shapes: Vec<RegionShape> =
            read.iter().filter_map(|e| extract_shape(e).ok()).collect();
        let left = outside
            .iter()
            .filter(|p| !read_shapes.iter().any(|s| s.in_polygon(**p)))
            .count();
        let km = buffer_m / 1000.0;
        if !read.is_empty() {
            let names: Vec<&str> = read.iter().map(|e| e.name.as_str()).collect();
            self.add_notice(
                ds_id,
                Severity::Info,
                format!(
                    "Part of the {km:.1} km buffer lies outside the {} extract ({} of {n} test \
                     points). Roads in that extract cross into {}, so the roads in the buffer \
                     are read from {} as well. An element found in more than one extract is kept \
                     as the {} extract has it.",
                    name,
                    outside.len(),
                    names.join(" and "),
                    if names.len() == 1 {
                        "that extract"
                    } else {
                        "those extracts"
                    },
                    plan.primary.name
                ),
            );
        }
        if left > 0 {
            let unread: Vec<&str> = candidates
                .iter()
                .filter(|c| !read.iter().any(|r| r.id == c.id))
                .map(|c| c.name.as_str())
                .collect();
            let mut text = format!(
                "Part of the {km:.1} km buffer lies outside the {} extract{} ({left} of {n} test \
                 points). Roads there are missing from the network.",
                name,
                if read.is_empty() {
                    ""
                } else {
                    " and the extracts read with it"
                }
            );
            if !unread.is_empty() {
                let one = unread.len() == 1;
                text.push_str(&format!(
                    " The {} extract{} cover{} part of it and {} not read, because no road in \
                     the {} extract crosses into {}.",
                    unread.join(" and "),
                    if one { "" } else { "s" },
                    if one { "s" } else { "" },
                    if one { "is" } else { "are" },
                    name,
                    if one { "it" } else { "them" },
                ));
            }
            self.add_notice(ds_id, Severity::Warning, text);
        }
    }

    /// Park-and-ride lots ([`PARK_RIDE_RULE`]) in the region's counties and
    /// the [`OsmOptions::buffer_m`] around them, read from the same
    /// required OpenStreetMap extracts as [`DataSession::osm_network`]. Each
    /// file is read on each call. Lots in optional buffer-only files are omitted.
    pub fn osm_park_and_ride(&mut self, region: &Region, opts: &OsmOptions) -> Result<OsmParkRide> {
        let counties = self.tiger_boundaries(TigerLayer::County, region, YearChoice::Latest)?;
        self.park_and_ride_in(region, &counties, opts)
    }

    fn park_and_ride_in(
        &mut self,
        region: &Region,
        counties: &Boundaries,
        opts: &OsmOptions,
    ) -> Result<OsmParkRide> {
        if counties.features.is_empty() {
            return Err(DataError::Invalid(format!(
                "no county polygons were found for {}",
                region.name
            )));
        }
        let polygon = RegionShape::from_boundaries(counties, 0.0)?;
        let buffered = RegionShape::from_boundaries(counties, opts.buffer_m)?;
        let plan = self.geofabrik_extract_for(counties, &polygon, opts.extract_id.as_deref())?;
        let (source, path, required_files) = self.required_geofabrik_files(&plan, opts)?;
        let cancel = self.cancel_flag();
        let (mut lots, mut relations_skipped, mut incomplete_ways) =
            park_and_ride_from_pbf(&path, &buffered, &cancel)?;
        for file in required_files {
            let (extra, skipped, incomplete) =
                park_and_ride_from_pbf(&file.path, &buffered, &cancel)?;
            lots.extend(extra);
            relations_skipped += skipped;
            incomplete_ways += incomplete;
        }
        // IDs are unique within each OSM object type. Retain the first
        // catalog ID's copy, as the road merge does.
        lots.sort_by(|a, b| a.osm_type.cmp(&b.osm_type).then(a.osm_id.cmp(&b.osm_id)));
        lots.dedup_by(|a, b| a.osm_type == b.osm_type && a.osm_id == b.osm_id);
        Ok(OsmParkRide {
            lots,
            relations_skipped,
            incomplete_ways,
            source,
            rule: PARK_RIDE_RULE.to_string(),
        })
    }

    fn region_notices(&mut self, d: &OsmNetworkData, ds_id: &str) {
        if d.missing_node_refs > 0 {
            self.add_notice(
                ds_id,
                Severity::Warning,
                format!(
                    "{} node reference(s) in the extracted ways point to nodes that are not in \
                     the extract; those ways are incomplete.",
                    d.missing_node_refs
                ),
            );
        }
        if d.undecodable_tag_elements > 0 {
            self.add_notice(
                ds_id,
                Severity::Warning,
                format!(
                    "{} element(s) had tags that are not valid UTF-8; those tags are missing.",
                    d.undecodable_tag_elements
                ),
            );
        }
    }

    /// Chooses the extract and says how.
    fn geofabrik_extract_for(
        &mut self,
        counties: &Boundaries,
        polygon: &RegionShape,
        override_id: Option<&str>,
    ) -> Result<ExtractPlan> {
        let text = self.catalog_text(
            GEOFABRIK_INDEX_URL,
            "Geofabrik extract catalog",
            Expect::Json,
            "geofabrik-index",
            SnapshotMeta {
                title:
                    "Geofabrik download server catalog of OpenStreetMap extracts (index-v1.json)"
                        .into(),
                publisher: GEOFABRIK_PUBLISHER.into(),
                license: format!(
                    "Extract boundaries are derived from OpenStreetMap data. {OSM_LICENSE}"
                ),
                attribution: OSM_ATTRIBUTION.into(),
                vintage: String::new(),
                vintage_method: "the catalog as retrieved; re-read after the session's index age \
                                 (24 hours by default)"
                    .into(),
            },
        )?;
        let all = parse_geofabrik_index(&text.text)?;
        if let Some(id) = override_id {
            let e = all.iter().find(|e| e.id == id).ok_or_else(|| {
                DataError::Invalid(format!("Geofabrik's catalog has no extract with ID {id:?}"))
            })?;
            return Ok(ExtractPlan {
                primary: e.clone(),
                additional: Vec::new(),
                method: format!(
                    "extract {id} set by the caller (override); catalog {}",
                    text.describe()
                ),
                catalog: all,
            });
        }
        let (required, n) = choose_extracts(&all, counties, polygon).ok_or_else(|| {
            DataError::Invalid(
                "The Geofabrik catalog does not provide full coverage for the study counties."
                    .into(),
            )
        })?;
        let primary = required[0].clone();
        let method = if required.len() == 1 {
            format!(
                "smallest of {n} extract(s) in Geofabrik's catalog whose boundary contains every \
                 vertex of the region's county polygons (about {:.0} square km); catalog {}",
                primary.area_m2 / 1e6,
                text.describe()
            )
        } else {
            format!(
                "The smallest extracts covering each state's study counties cover about {:.0} square km in total. \
                 Overlapping features use the first copy in catalog ID order. Catalog {}.",
                required.iter().map(|e| e.area_m2).sum::<f64>() / 1e6,
                text.describe()
            )
        };
        let additional = required.into_iter().skip(1).cloned().collect();
        Ok(ExtractPlan {
            primary,
            additional,
            method,
            catalog: all,
        })
    }

    /// Get the same required files for both roads and park-and-ride lots.
    /// An offline plan needs all missing files, including the first one.
    fn required_geofabrik_files(
        &mut self,
        plan: &ExtractPlan,
        opts: &OsmOptions,
    ) -> Result<(OsmSource, std::path::PathBuf, Vec<NeighborPbf>)> {
        let extract = &plan.primary;
        let ds_id = format!("osm-geofabrik-{}", slug(&extract.id));
        let (pbf, header, ts, ts_method, md5_ok) = match self.geofabrik_pbf(extract, &ds_id, opts) {
            Err(DataError::MissingFromCache { mut items }) => {
                match self.neighbor_pbfs(&plan.additional, opts) {
                    Err(DataError::MissingFromCache { items: others }) => items.extend(others),
                    Err(e) => return Err(e),
                    Ok(_) => {}
                }
                return Err(DataError::MissingFromCache { items });
            }
            first => first?,
        };
        let additional = self.neighbor_pbfs(&plan.additional, opts)?;
        let mut method = plan.method.clone();
        for (e, file) in plan.additional.iter().zip(&additional) {
            method.push_str(&format!(
                " Also required for the study counties is {} (edits up to {}, SHA-256 {}).",
                e.id, file.vintage, file.sha256
            ));
        }
        let name = pbf.path.file_name().unwrap_or_default().to_string_lossy();
        let source = OsmSource {
            extract_id: extract.id.clone(),
            extract_name: extract.name.clone(),
            extract_method: method,
            pbf_url: extract.pbf_url.clone(),
            file_url: match extract.pbf_url.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{name}"),
                None => extract.pbf_url.clone(),
            },
            data_timestamp_utc: ts,
            timestamp_method: ts_method,
            header,
            pbf_size_bytes: pbf.record.size_bytes,
            pbf_sha256: pbf.record.sha256,
            md5_verified: md5_ok,
            retrieved_utc: pbf.record.retrieved_utc,
        };
        Ok((source, pbf.path, additional))
    }

    /// The extract's PBF file: a cached copy when there is one (and it is not
    /// older than `max_age`), else a download. Returns the file, its header,
    /// the data timestamp, how the timestamp was found, and whether the MD5
    /// matched.
    #[allow(clippy::type_complexity)]
    fn geofabrik_pbf(
        &mut self,
        ex: &GeofabrikExtract,
        ds_id: &str,
        opts: &OsmOptions,
    ) -> Result<(CachedFile, PbfHeader, String, String, bool)> {
        let (snaps, bad) = self.snapshots(ds_id, ".osm.pbf");
        for b in bad {
            self.add_notice(
                ds_id,
                Severity::Info,
                format!("A cached extract was not used: {b}"),
            );
        }
        if let Some(newest) = snaps.into_iter().next() {
            let fresh = match opts.max_age {
                None => true,
                Some(m) => age_secs(&newest.record.retrieved_utc)
                    .is_some_and(|a| a >= 0 && (a as u64) <= m.as_secs()),
            };
            if fresh || self.mode() == NetworkMode::Offline {
                let cf = self.reuse_snapshot(newest);
                let header = read_pbf_header(&cf.path)?;
                let md5_ok = cf
                    .record
                    .publisher_checksum
                    .as_ref()
                    .is_some_and(|c| c.verified);
                let ts = cf.record.vintage.clone();
                let method = cf.record.vintage_method.clone();
                return Ok((cf, header, ts, method, md5_ok));
            }
        }
        if self.mode() == NetworkMode::Offline {
            return Err(DataError::MissingFromCache {
                items: vec![MissingItem {
                    what: format!("OpenStreetMap extract for {}", ex.name),
                    url: ex.pbf_url.clone(),
                    cache_path: format!("{ds_id}/<data timestamp>/"),
                    reason: None,
                }],
            });
        }
        let incoming = self.incoming_path(ds_id, &last_segment(&ex.pbf_url))?;
        let label = format!("OpenStreetMap extract, {}", ex.name);
        let info = self
            .fetcher
            .download_resumable(&ex.pbf_url, Expect::Data, &label, &incoming)?;
        // Keep the dated name the redirect pointed to, when it is a usable
        // file name.
        let dated = last_segment(&info.final_url);
        let file_name =
            if dated.ends_with(".osm.pbf") && self.cache().path_for(ds_id, "x", &dated).is_ok() {
                dated
            } else {
                last_segment(&ex.pbf_url)
            };

        // Geofabrik's MD5 for the dated file.
        let md5_url = format!("{}.md5", info.final_url);
        let mut notes = Vec::new();
        let checksum = match self.fetcher.get_bytes(
            &md5_url,
            false,
            Expect::Data,
            "extract checksum",
            64 * 1024,
        ) {
            Ok((bytes, _)) => {
                let text = String::from_utf8_lossy(&bytes);
                let expected = md5::parse_md5sum(&text, &last_segment(&info.final_url))
                    .ok_or_else(|| DataError::parse(&md5_url, "no MD5 line for the file"))?;
                let actual = md5::md5_file(&incoming).map_err(|e| DataError::io(&incoming, &e))?;
                if actual != expected {
                    let _ = std::fs::remove_file(&incoming);
                    return Err(DataError::ChecksumMismatch {
                        url: info.final_url.clone(),
                        expected,
                        actual,
                    });
                }
                Some(PublisherChecksum {
                    algorithm: "MD5".into(),
                    expected,
                    covers: "the file as downloaded".into(),
                    checksum_url: md5_url.clone(),
                    verified: true,
                })
            }
            Err(e) => {
                notes.push(format!("no publisher checksum was available ({e})"));
                self.add_notice(
                    ds_id,
                    Severity::Warning,
                    format!(
                        "Geofabrik's MD5 for the {} extract could not be read, so the download \
                         was not checked against it.",
                        ex.name
                    ),
                );
                None
            }
        };
        let md5_ok = checksum.is_some();

        let header = read_pbf_header(&incoming)?;
        let (ts, method) = match header.replication_timestamp {
            Some(t) => (
                utc::format_rfc3339(t),
                "osmosis_replication_timestamp in the PBF file header: the time of the last \
                 OpenStreetMap edit included in the extract"
                    .to_string(),
            ),
            None => {
                let lm = info.last_modified.as_deref().and_then(utc::parse_http_date);
                self.add_notice(
                    ds_id,
                    Severity::Warning,
                    format!(
                        "The {} extract does not state its data timestamp; the server's file date \
                         is used instead.",
                        ex.name
                    ),
                );
                match lm {
                    Some(t) => (
                        utc::format_rfc3339(t),
                        "the PBF header has no replication timestamp; the server's Last-Modified \
                         date is used"
                            .to_string(),
                    ),
                    None => (
                        utc::now_rfc3339(),
                        "the PBF header has no replication timestamp and the server sent no \
                         Last-Modified date; the retrieval time is used"
                            .to_string(),
                    ),
                }
            }
        };
        if let Some(w) = &header.writing_program {
            notes.push(format!("written by {w}"));
        }
        let cf = self.commit_snapshot(
            &incoming,
            &info,
            ds_id,
            &stamp_of(&ts),
            &file_name,
            &ex.pbf_url,
            SnapshotMeta {
                title: format!("OpenStreetMap extract: {} (Geofabrik)", ex.name),
                publisher: GEOFABRIK_PUBLISHER.into(),
                license: OSM_LICENSE.into(),
                attribution: OSM_ATTRIBUTION.into(),
                vintage: ts.clone(),
                vintage_method: method.clone(),
            },
            checksum,
            notes,
        )?;
        Ok((cf, header, ts, method, md5_ok))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal protocol buffers writer, enough to build PBF test files by
    /// hand from the field numbers in fileformat.proto and osmformat.proto.
    #[derive(Default)]
    pub(crate) struct Msg(pub Vec<u8>);

    impl Msg {
        fn key(&mut self, field: u64, wire: u64) {
            put_uv(&mut self.0, (field << 3) | wire);
        }
        pub fn uint(&mut self, field: u64, v: u64) -> &mut Self {
            self.key(field, 0);
            put_uv(&mut self.0, v);
            self
        }
        pub fn sint(&mut self, field: u64, v: i64) -> &mut Self {
            self.key(field, 0);
            put_sv(&mut self.0, v);
            self
        }
        pub fn bytes(&mut self, field: u64, b: &[u8]) -> &mut Self {
            self.key(field, 2);
            put_uv(&mut self.0, b.len() as u64);
            self.0.extend_from_slice(b);
            self
        }
        pub fn packed_u(&mut self, field: u64, vals: &[u64]) -> &mut Self {
            let mut p = Vec::new();
            for &v in vals {
                put_uv(&mut p, v);
            }
            self.bytes(field, &p)
        }
        pub fn packed_s(&mut self, field: u64, vals: &[i64]) -> &mut Self {
            let mut p = Vec::new();
            for &v in vals {
                put_sv(&mut p, v);
            }
            self.bytes(field, &p)
        }
    }

    fn deltas(v: &[i64]) -> Vec<i64> {
        let mut prev = 0;
        v.iter()
            .map(|&x| {
                let d = x - prev;
                prev = x;
                d
            })
            .collect()
    }

    /// One file block: BlobHeader length (4 bytes, big-endian), BlobHeader,
    /// Blob (zlib-compressed).
    fn block(kind: &str, payload: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(payload).unwrap();
        let zdata = z.finish().unwrap();
        let mut blob = Msg::default();
        blob.uint(2, payload.len() as u64).bytes(3, &zdata);
        let mut hdr = Msg::default();
        hdr.bytes(1, kind.as_bytes()).uint(3, blob.0.len() as u64);
        let mut out = (hdr.0.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&hdr.0);
        out.extend_from_slice(&blob.0);
        out
    }

    pub(crate) struct TNode {
        pub id: i64,
        pub lon: f64,
        pub lat: f64,
        pub version: i32,
        pub tags: Vec<(&'static str, &'static str)>,
    }

    pub(crate) struct TWay {
        pub id: i64,
        pub version: i32,
        pub refs: Vec<i64>,
        pub tags: Vec<(&'static str, &'static str)>,
    }

    fn e7(x: f64) -> i64 {
        (x * 1e7).round() as i64
    }

    /// Builds a PBF: a header block, a block of dense nodes, a block of plain
    /// nodes, and a block of ways.
    pub(crate) fn build_pbf(
        timestamp: Option<i64>,
        dense: &[TNode],
        plain: &[TNode],
        ways: &[TWay],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut h = Msg::default();
        h.bytes(4, b"OsmSchema-V0.6")
            .bytes(4, b"DenseNodes")
            .bytes(16, b"tm-data test");
        if let Some(t) = timestamp {
            h.uint(32, t as u64).uint(33, 4972);
        }
        out.extend(block("OSMHeader", &h.0));

        // String table shared by a block: index 0 is the empty string.
        let table = |strs: &mut Vec<String>, s: &str| -> u64 {
            match strs.iter().position(|x| x == s) {
                Some(i) => i as u64,
                None => {
                    strs.push(s.to_string());
                    (strs.len() - 1) as u64
                }
            }
        };
        let finish = |strs: &[String], group: &Msg| -> Vec<u8> {
            let mut st = Msg::default();
            for s in strs {
                st.bytes(1, s.as_bytes());
            }
            let mut pb = Msg::default();
            pb.bytes(1, &st.0).bytes(2, &group.0);
            pb.0
        };

        // Dense nodes.
        let mut strs = vec![String::new()];
        let mut kv = Vec::new();
        for n in dense {
            for (k, v) in &n.tags {
                kv.push(table(&mut strs, k));
                kv.push(table(&mut strs, v));
            }
            kv.push(0);
        }
        let ids: Vec<i64> = dense.iter().map(|n| n.id).collect();
        let lats: Vec<i64> = dense.iter().map(|n| e7(n.lat)).collect();
        let lons: Vec<i64> = dense.iter().map(|n| e7(n.lon)).collect();
        let zeros = vec![0i64; dense.len()];
        let mut info = Msg::default();
        info.packed_u(
            1,
            &dense.iter().map(|n| n.version as u64).collect::<Vec<_>>(),
        )
        .packed_s(2, &zeros)
        .packed_s(3, &zeros)
        .packed_s(4, &zeros)
        .packed_s(5, &zeros);
        let mut dn = Msg::default();
        dn.packed_s(1, &deltas(&ids))
            .bytes(5, &info.0)
            .packed_s(8, &deltas(&lats))
            .packed_s(9, &deltas(&lons))
            .packed_u(10, &kv);
        let mut g = Msg::default();
        g.bytes(2, &dn.0);
        out.extend(block("OSMData", &finish(&strs, &g)));

        // Plain nodes.
        let mut strs = vec![String::new()];
        let mut g = Msg::default();
        for n in plain {
            let mut m = Msg::default();
            let keys: Vec<u64> = n.tags.iter().map(|(k, _)| table(&mut strs, k)).collect();
            let vals: Vec<u64> = n.tags.iter().map(|(_, v)| table(&mut strs, v)).collect();
            let mut inf = Msg::default();
            inf.uint(1, n.version as u64);
            m.sint(1, n.id)
                .packed_u(2, &keys)
                .packed_u(3, &vals)
                .bytes(4, &inf.0);
            m.sint(8, e7(n.lat)).sint(9, e7(n.lon));
            g.bytes(1, &m.0);
        }
        out.extend(block("OSMData", &finish(&strs, &g)));

        // Ways.
        let mut strs = vec![String::new()];
        let mut g = Msg::default();
        for w in ways {
            let mut m = Msg::default();
            let keys: Vec<u64> = w.tags.iter().map(|(k, _)| table(&mut strs, k)).collect();
            let vals: Vec<u64> = w.tags.iter().map(|(_, v)| table(&mut strs, v)).collect();
            let mut inf = Msg::default();
            inf.uint(1, w.version as u64);
            m.uint(1, w.id as u64)
                .packed_u(2, &keys)
                .packed_u(3, &vals)
                .bytes(4, &inf.0);
            m.packed_s(8, &deltas(&w.refs));
            g.bytes(3, &m.0);
        }
        out.extend(block("OSMData", &finish(&strs, &g)));
        out
    }

    fn n(id: i64, lon: f64, lat: f64, tags: Vec<(&'static str, &'static str)>) -> TNode {
        TNode {
            id,
            lon,
            lat,
            version: id as i32 + 1,
            tags,
        }
    }

    /// The test county: a 0.2-degree square near Burlington.
    pub(crate) fn county_rings() -> Vec<Vec<LonLat>> {
        vec![vec![
            LonLat {
                lon: -73.2,
                lat: 44.4,
            },
            LonLat {
                lon: -73.0,
                lat: 44.4,
            },
            LonLat {
                lon: -73.0,
                lat: 44.6,
            },
            LonLat {
                lon: -73.2,
                lat: 44.6,
            },
            LonLat {
                lon: -73.2,
                lat: 44.4,
            },
        ]]
    }

    /// Nodes and ways that exercise every rule. Buffer: 1 km.
    pub(crate) fn fixture_pbf(timestamp: Option<i64>) -> Vec<u8> {
        let dense = vec![
            n(1, -73.1, 44.5, vec![("highway", "traffic_signals")]),
            n(2, -73.05, 44.55, vec![]),
            // 500 m east of the east edge: in the 1 km buffer.
            n(3, -72.9937, 44.5, vec![]),
            // 3 km east: outside the buffer, inside the 20 km margin.
            n(4, -72.962, 44.5, vec![("crossing", "zebra")]),
            // 55 km east: beyond the margin, needs the third pass.
            n(5, -72.3, 44.5, vec![]),
        ];
        let plain = vec![
            n(6, -72.962, 44.51, vec![("barrier", "gate")]),
            n(7, -73.15, 44.45, vec![("barrier", "bollard")]),
            n(8, -73.14, 44.45, vec![("amenity", "bench")]),
            n(9, -73.13, 44.45, vec![]),
        ];
        let ways = vec![
            TWay {
                id: 100,
                version: 3,
                refs: vec![1, 2],
                tags: vec![("highway", "residential"), ("name", "Pine Street")],
            },
            TWay {
                id: 101,
                version: 7,
                refs: vec![2, 4, 5],
                tags: vec![
                    ("highway", "primary"),
                    ("maxspeed", "50 mph"),
                    ("lanes", "2"),
                    ("ref", "VT 15"),
                ],
            },
            TWay {
                id: 102,
                version: 1,
                refs: vec![4, 6],
                tags: vec![("highway", "footway")],
            },
            TWay {
                id: 103,
                version: 1,
                refs: vec![1, 2, 7, 1],
                tags: vec![("building", "yes")],
            },
            TWay {
                id: 104,
                version: 2,
                refs: vec![3, 4],
                tags: vec![
                    ("highway", "service"),
                    ("oneway", "yes"),
                    ("surface", "gravel"),
                ],
            },
            TWay {
                id: 105,
                version: 1,
                refs: vec![1, 999],
                tags: vec![("highway", "track")],
            },
        ];
        build_pbf(timestamp, &dense, &plain, &ways)
    }

    fn write_temp(tag: &str, bytes: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = crate::session::tests::temp_dir(tag);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.osm.pbf");
        std::fs::write(&p, bytes).unwrap();
        (dir, p)
    }

    #[test]
    fn reads_hand_built_pbf_and_applies_every_rule() {
        let (dir, p) = write_temp("pbf", &fixture_pbf(Some(1_794_600_000)));
        let h = read_pbf_header(&p).unwrap();
        assert_eq!(h.replication_timestamp, Some(1_794_600_000));
        assert_eq!(h.replication_sequence, Some(4972));
        assert_eq!(h.writing_program.as_deref(), Some("tm-data test"));

        let region = RegionShape::new(&county_rings(), 1_000.0).unwrap();
        let x = extract_from_pbf(&p, &region, &CancelFlag::new()).unwrap();
        let way_ids: Vec<i64> = x.ways.iter().map(|w| w.id).collect();
        // 102 has no node in the region; 103 has no highway tag.
        assert_eq!(way_ids, vec![100, 101, 104, 105]);
        let node_ids: Vec<i64> = x.nodes.iter().map(|n| n.id).collect();
        // 6: outside. 7: kept alone (barrier in region). 8: key not listed.
        // 9: untagged and unused.
        assert_eq!(node_ids, vec![1, 2, 3, 4, 5, 7]);
        assert_eq!(x.passes, 3, "node 5 lies beyond the near margin");
        assert_eq!(x.missing_node_refs, 1, "way 105 points to node 999");
        assert_eq!(x.undecodable_tag_elements, 0);

        let by = |id: i64| x.nodes.iter().find(|n| n.id == id).unwrap();
        assert!(by(1).in_region && by(2).in_region && by(3).in_region);
        assert!(!by(4).in_region && !by(5).in_region);
        assert_eq!(
            by(4).tags,
            vec![("crossing".to_string(), "zebra".to_string())]
        );
        assert_eq!(by(1).version, Some(2));
        assert_eq!(by(7).version, Some(8), "plain node version");
        assert_eq!((by(1).lat_e7, by(1).lon_e7), (445_000_000, -731_000_000));
        let w101 = x.ways.iter().find(|w| w.id == 101).unwrap();
        assert_eq!(w101.version, Some(7));
        assert_eq!(w101.node_ids, vec![2, 4, 5]);
        let keys: Vec<&str> = w101.tags.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec!["highway", "maxspeed", "lanes", "ref"],
            "tags in published order"
        );

        // Coverage.
        let counties = RegionShape::new(&county_rings(), 0.0).unwrap();
        let c = compute_coverage(&x.nodes, &x.ways, &counties);
        assert_eq!(c.ways, 4);
        let hw: Vec<&str> = c.by_highway.iter().map(|s| s.highway.as_str()).collect();
        assert_eq!(hw, vec!["primary", "residential", "service", "track"]);
        assert_eq!(
            (c.with_maxspeed, c.with_lanes, c.with_oneway, c.with_surface),
            (1, 1, 1, 1)
        );
        let res = &c.by_highway[1];
        let want = crate::geo::haversine_m(
            LonLat {
                lon: -73.1,
                lat: 44.5,
            },
            LonLat {
                lon: -73.05,
                lat: 44.55,
            },
        ) / 1000.0;
        assert!((res.length_km - want).abs() < 1e-12);
        assert!((res.length_in_counties_km - want).abs() < 1e-6);
        // The primary way runs from node 2 to 55 km east; only the part
        // west of -73.0 is in the county.
        let pri = &c.by_highway[0];
        assert!(
            pri.length_km > 60.0 && pri.length_in_counties_km < 6.0,
            "{pri:?}"
        );
        assert_eq!(c.nodes_by_highway, vec![("traffic_signals".to_string(), 1)]);
        assert_eq!(c.nodes_by_barrier, vec![("bollard".to_string(), 1)]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn region_file_round_trip_and_damage() {
        let (dir, p) = write_temp("pbfrt", &fixture_pbf(Some(1_794_600_000)));
        let region = RegionShape::new(&county_rings(), 1_000.0).unwrap();
        let counties = RegionShape::new(&county_rings(), 0.0).unwrap();
        let x = extract_from_pbf(&p, &region, &CancelFlag::new()).unwrap();
        let mut nodes = x.nodes;
        // Negative IDs, a missing version, and non-ASCII text survive.
        nodes.insert(
            0,
            OsmNode {
                id: -5,
                version: None,
                lat_e7: -900_000_000,
                lon_e7: 1_800_000_000,
                in_region: false,
                tags: vec![("name".into(), "Caf\u{e9} \u{2013} \u{6771}".into())],
            },
        );
        let d = OsmNetworkData {
            source: OsmSource {
                extract_id: "us/testland".into(),
                extract_name: "us/testland".into(),
                extract_method: "test".into(),
                pbf_url: "https://h.test/x-latest.osm.pbf".into(),
                file_url: "https://h.test/x-261113.osm.pbf".into(),
                data_timestamp_utc: "2026-11-13T21:22:20Z".into(),
                timestamp_method: "header".into(),
                header: PbfHeader::default(),
                pbf_size_bytes: 1,
                pbf_sha256: "ab".into(),
                md5_verified: true,
                retrieved_utc: "2026-11-14T00:00:00Z".into(),
            },
            region_name: "Test".into(),
            counties: vec!["50007".into()],
            boundary_year: 2026,
            buffer_m: 1000.0,
            coverage: compute_coverage(&nodes, &x.ways, &counties),
            nodes,
            ways: x.ways,
            missing_node_refs: 1,
            undecodable_tag_elements: 0,
            pbf_passes: 3,
            attribution: OSM_ATTRIBUTION.into(),
            license: OSM_LICENSE.into(),
        };
        let bytes = encode_region_file(&d);
        assert_eq!(&bytes[..8], b"TMOSMREG");
        let back = decode_region_file(&bytes).unwrap();
        assert_eq!(back, d);
        // Same input, same bytes.
        assert_eq!(encode_region_file(&back), bytes);
        // Damage is caught: a flipped byte in the compressed body, a wrong
        // version, and a truncated file.
        let mut bad = bytes.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x55;
        assert!(decode_region_file(&bad).is_err());
        let mut v2 = bytes.clone();
        v2[8] = 2;
        let e = decode_region_file(&v2).unwrap_err().to_string();
        assert!(e.contains("format version 2"), "{e}");
        assert!(decode_region_file(&bytes[..bytes.len() - 9]).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_timestamp_reads_as_none() {
        let (dir, p) = write_temp("pbfnots", &fixture_pbf(None));
        assert_eq!(read_pbf_header(&p).unwrap().replication_timestamp, None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A catalog with a large extract and a small one that contains the test
    /// county, plus one that does not.
    pub(crate) fn catalog_json(pbf_url: &str) -> String {
        format!(
            r#"{{"type":"FeatureCollection","features":[
 {{"type":"Feature","properties":{{"id":"north-america","name":"North America","urls":{{"pbf":"https://h.test/na-latest.osm.pbf"}}}},
   "geometry":{{"type":"MultiPolygon","coordinates":[[[[-170,10],[-50,10],[-50,80],[-170,80],[-170,10]]]]}}}},
 {{"type":"Feature","properties":{{"id":"us/testland","parent":"north-america","name":"us/testland","urls":{{"pbf":"{pbf_url}"}}}},
   "geometry":{{"type":"MultiPolygon","coordinates":[[[[-73.5,44.0],[-72.5,44.0],[-72.5,45.0],[-73.5,45.0],[-73.5,44.0]]]]}}}},
 {{"type":"Feature","properties":{{"id":"us/elsewhere","parent":"north-america","name":"us/elsewhere","urls":{{"pbf":"https://h.test/e.osm.pbf"}}}},
   "geometry":{{"type":"Polygon","coordinates":[[[-80,40],[-79,40],[-79,41],[-80,41],[-80,40]]]}}}},
 {{"type":"Feature","properties":{{"id":"no-geometry","urls":{{"pbf":"https://h.test/n.osm.pbf"}}}},"geometry":null}}
]}}"#
        )
    }

    #[test]
    fn chooses_smallest_containing_extract() {
        let all = parse_geofabrik_index(&catalog_json("https://h.test/t-latest.osm.pbf")).unwrap();
        assert_eq!(all.len(), 3, "the feature without geometry is skipped");
        let counties = RegionShape::new(&county_rings(), 0.0).unwrap();
        let (e, n) = choose_extract(&all, &counties).unwrap();
        assert_eq!(e.id, "us/testland");
        assert_eq!(n, 2);
        // A region straddling the small extract's edge falls back to the big one.
        let wide = vec![vec![
            LonLat {
                lon: -73.6,
                lat: 44.4,
            },
            LonLat {
                lon: -73.0,
                lat: 44.4,
            },
            LonLat {
                lon: -73.0,
                lat: 44.6,
            },
            LonLat {
                lon: -73.6,
                lat: 44.6,
            },
        ]];
        let wide = RegionShape::new(&wide, 0.0).unwrap();
        assert_eq!(choose_extract(&all, &wide).unwrap().0.id, "north-america");
        // The buffer test finds the part of a 5 km buffer beyond the small
        // extract only when the county is near its edge.
        let ex = extract_shape(e).unwrap();
        assert_eq!(buffer_beyond_extract(&counties, &ex, 5_000.0).1, 0);
        let edge = RegionShape::new(
            &[vec![
                LonLat {
                    lon: -73.49,
                    lat: 44.4,
                },
                LonLat {
                    lon: -73.3,
                    lat: 44.4,
                },
                LonLat {
                    lon: -73.3,
                    lat: 44.6,
                },
                LonLat {
                    lon: -73.49,
                    lat: 44.6,
                },
            ]],
            0.0,
        )
        .unwrap();
        assert!(buffer_beyond_extract(&edge, &ex, 5_000.0).1 > 0);
    }

    pub(crate) fn county_boundaries() -> Boundaries {
        Boundaries {
            layer: TigerLayer::County,
            year: 2099,
            coordinates: crate::tiger::TIGER_COORDINATES.into(),
            prj: String::new(),
            features: vec![crate::tiger::Feature {
                geoid: "50007".into(),
                name: "Test County".into(),
                land_area_m2: 0,
                water_area_m2: 0,
                internal_point: LonLat {
                    lon: -73.1,
                    lat: 44.5,
                },
                rings: vec![crate::tiger::Ring {
                    exterior: true,
                    points: county_rings().remove(0),
                }],
                attributes: Vec::new(),
            }],
        }
    }

    pub(crate) fn test_region() -> Region {
        Region::new(
            "Test County",
            [crate::region::CountyFips::new("50", "007").unwrap()],
        )
        .unwrap()
    }

    const TS: i64 = 1_794_600_000;
    const PBF_URL: &str = "https://h.test/us/testland-latest.osm.pbf";

    fn osm_script(pbf: &[u8], md5_text: &str) -> crate::fetch::tests::Script {
        use crate::fetch::tests::{Script, ok};
        Script::new(vec![
            ok(200, vec![], catalog_json(PBF_URL).as_bytes()),
            ok(
                200,
                vec![("etag", "\"e1\"".into()), ("accept-ranges", "bytes".into())],
                pbf,
            ),
            ok(200, vec![], md5_text.as_bytes()),
        ])
    }

    #[test]
    fn session_downloads_once_then_reuses_and_works_offline() {
        use crate::provenance::CacheStatus;
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("osm-session");
        let pbf = fixture_pbf(Some(TS));
        let md5_text = format!("{}  testland-latest.osm.pbf\n", md5::md5_hex(&pbf));
        let script = osm_script(&pbf, &md5_text);
        let (region, bounds) = (test_region(), county_boundaries());
        let opts = OsmOptions {
            buffer_m: 1_000.0,
            ..OsmOptions::default()
        };

        let mut s = session(&script, &root, NetworkMode::Online);
        let d = s.osm_network_in(&region, &bounds, &opts).unwrap();
        assert_eq!(s.stats().requests, 3);
        let ids: Vec<i64> = d.ways.iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![100, 101, 104, 105]);
        assert_eq!(d.source.extract_id, "us/testland");
        assert!(
            d.source.extract_method.contains("smallest of 2"),
            "{}",
            d.source.extract_method
        );
        assert_eq!(d.source.data_timestamp_utc, utc::format_rfc3339(TS));
        assert!(d.source.md5_verified);
        assert_eq!(d.source.header.replication_sequence, Some(4972));
        assert_eq!(d.attribution, "\u{a9} OpenStreetMap contributors");
        let l = s.ledger();
        let rec = |id: &str| {
            l.records_for(id)
                .next()
                .unwrap_or_else(|| panic!("no {id}"))
                .clone()
        };
        assert_eq!(rec("geofabrik-index").cache_status, CacheStatus::Downloaded);
        let p = rec("osm-geofabrik-us-testland");
        assert_eq!(p.cache_status, CacheStatus::Downloaded);
        assert_eq!(p.vintage, utc::format_rfc3339(TS));
        assert_eq!(p.license, OSM_LICENSE);
        let pc = p.publisher_checksum.as_ref().unwrap();
        assert!(pc.verified && pc.algorithm == "MD5");
        assert_eq!(rec("osm-region").cache_status, CacheStatus::Extracted);
        assert!(l.verify(s.cache()).iter().all(|v| v.ok));
        assert!(
            l.notices
                .iter()
                .any(|n| n.message.contains("1 node reference")),
            "{:?}",
            l.notices
        );

        // A second online session downloads nothing (the script is empty).
        let mut s2 = session(&script, &root, NetworkMode::Online);
        let d2 = s2.osm_network_in(&region, &bounds, &opts).unwrap();
        assert_eq!(d2, d);
        assert_eq!(s2.stats().requests, 0);
        assert!(
            s2.ledger()
                .records
                .iter()
                .all(|r| r.cache_status != CacheStatus::Downloaded)
        );

        // Offline, the same answer.
        let mut s3 = session(&script, &root, NetworkMode::Offline);
        assert_eq!(s3.osm_network_in(&region, &bounds, &opts).unwrap(), d);

        // Offline with the region file deleted: rebuilt from the cached PBF,
        // byte for byte.
        let region_file = root.join(&rec("osm-region").cache_path);
        let before = std::fs::read(&region_file).unwrap();
        std::fs::remove_file(&region_file).unwrap();
        let mut s4 = session(&script, &root, NetworkMode::Offline);
        assert_eq!(s4.osm_network_in(&region, &bounds, &opts).unwrap(), d);
        assert_eq!(std::fs::read(&region_file).unwrap(), before);
        assert_eq!(s4.stats().requests, 0);

        // Offline with nothing cached names what is missing.
        let empty = temp_dir("osm-empty");
        let mut s5 = session(&script, &empty, NetworkMode::Offline);
        let e = s5.osm_network_in(&region, &bounds, &opts).unwrap_err();
        assert!(matches!(e, DataError::MissingFromCache { .. }));
        assert!(e.to_string().contains("Geofabrik extract catalog"), "{e}");
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&empty).ok();
    }

    #[test]
    fn a_download_that_fails_its_md5_is_not_kept() {
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("osm-md5");
        let pbf = fixture_pbf(Some(TS));
        let wrong = format!("{}  testland-latest.osm.pbf\n", md5::md5_hex(b"other"));
        let script = osm_script(&pbf, &wrong);
        let mut s = session(&script, &root, NetworkMode::Online);
        let e = s
            .osm_network_in(&test_region(), &county_boundaries(), &OsmOptions::default())
            .unwrap_err();
        assert!(matches!(e, DataError::ChecksumMismatch { .. }), "{e}");
        let (snaps, _) = s.snapshots("osm-geofabrik-us-testland", ".osm.pbf");
        assert!(snaps.is_empty());
        assert!(s.ledger().records_for("osm-geofabrik").next().is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// A catalog of three neighboring state extracts and their parent:
    /// testland (-73.5 to -72.5), nextland to its east (from -72.52, so the
    /// two overlap along the line, as Geofabrik's do), and lakeland to its
    /// south (below 44.0).
    pub(crate) fn neighbor_catalog(own_url: &str, next_url: &str) -> String {
        format!(
            r#"{{"type":"FeatureCollection","features":[
 {{"type":"Feature","properties":{{"id":"north-america","name":"North America","urls":{{"pbf":"https://h.test/na-latest.osm.pbf"}}}},
   "geometry":{{"type":"MultiPolygon","coordinates":[[[[-170,10],[-50,10],[-50,80],[-170,80],[-170,10]]]]}}}},
 {{"type":"Feature","properties":{{"id":"us/testland","parent":"north-america","name":"us/testland","urls":{{"pbf":"{own_url}"}}}},
   "geometry":{{"type":"MultiPolygon","coordinates":[[[[-73.5,44.0],[-72.5,44.0],[-72.5,45.0],[-73.5,45.0],[-73.5,44.0]]]]}}}},
 {{"type":"Feature","properties":{{"id":"us/nextland","parent":"north-america","name":"us/nextland","urls":{{"pbf":"{next_url}"}}}},
   "geometry":{{"type":"MultiPolygon","coordinates":[[[[-72.52,44.0],[-71.5,44.0],[-71.5,45.0],[-72.52,45.0],[-72.52,44.0]]]]}}}},
 {{"type":"Feature","properties":{{"id":"us/lakeland","parent":"north-america","name":"us/lakeland","urls":{{"pbf":"https://h.test/us/lakeland-latest.osm.pbf"}}}},
   "geometry":{{"type":"MultiPolygon","coordinates":[[[[-73.5,43.0],[-72.5,43.0],[-72.5,44.01],[-73.5,44.01],[-73.5,43.0]]]]}}}}
]}}"#
        )
    }

    /// A county in the southeast corner of testland: its 5 km buffer
    /// reaches into nextland and lakeland.
    fn corner_rings() -> Vec<Vec<LonLat>> {
        let p = |lon, lat| LonLat { lon, lat };
        vec![vec![
            p(-72.7, 44.02),
            p(-72.53, 44.02),
            p(-72.53, 44.2),
            p(-72.7, 44.2),
            p(-72.7, 44.02),
        ]]
    }

    fn corner_boundaries() -> Boundaries {
        let mut b = county_boundaries();
        b.features[0].rings[0].points = corner_rings().remove(0);
        b
    }

    #[test]
    fn neighbors_are_the_extracts_that_cover_the_buffer_beyond_the_region_extract() {
        let all = parse_geofabrik_index(&neighbor_catalog("https://h.test/a", "https://h.test/b"))
            .unwrap();
        let own = all.iter().find(|e| e.id == "us/testland").unwrap();
        // A county well inside its extract has none.
        let inner = RegionShape::new(&county_rings(), 0.0).unwrap();
        assert!(neighbor_candidates(&all, own, &inner, 5_000.0).is_empty());
        // In the corner, the two states beside it; never the continent,
        // which contains the whole region.
        let corner = RegionShape::new(&corner_rings(), 0.0).unwrap();
        let ids: Vec<&str> = neighbor_candidates(&all, own, &corner, 5_000.0)
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, vec!["us/lakeland", "us/nextland"]);
        // No buffer, no neighbor.
        assert!(neighbor_candidates(&all, own, &corner, 0.0).is_empty());
        // A buffer point that only the continent covers gives no neighbor:
        // a county on testland's west edge, where no state extract lies.
        let west = RegionShape::new(
            &[vec![
                LonLat {
                    lon: -73.49,
                    lat: 44.4,
                },
                LonLat {
                    lon: -73.3,
                    lat: 44.4,
                },
                LonLat {
                    lon: -73.3,
                    lat: 44.6,
                },
                LonLat {
                    lon: -73.49,
                    lat: 44.6,
                },
            ]],
            0.0,
        )
        .unwrap();
        assert!(neighbor_candidates(&all, own, &west, 5_000.0).is_empty());
    }

    fn node(id: i64, lon: f64, lat: f64, in_region: bool) -> OsmNode {
        OsmNode {
            id,
            version: Some(1),
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
            in_region,
            tags: Vec::new(),
        }
    }

    fn way(id: i64, version: i32, refs: &[i64]) -> OsmWay {
        OsmWay {
            id,
            version: Some(version),
            node_ids: refs.to_vec(),
            tags: vec![("highway".into(), "primary".into())],
        }
    }

    #[test]
    fn a_road_enters_a_neighbor_only_through_a_node_in_the_buffer() {
        let next = RegionShape::new(
            &[vec![
                LonLat {
                    lon: -72.52,
                    lat: 44.0,
                },
                LonLat {
                    lon: -71.5,
                    lat: 44.0,
                },
                LonLat {
                    lon: -71.5,
                    lat: 45.0,
                },
                LonLat {
                    lon: -72.52,
                    lat: 45.0,
                },
            ]],
            0.0,
        )
        .unwrap();
        let nodes = vec![
            node(1, -72.6, 44.1, true),
            node(2, -72.51, 44.1, true),
            node(3, -72.0, 44.1, false),
            node(4, -72.4, 44.3, true),
        ];
        // Way 7 crosses the line: node 2 is in the buffer and in nextland.
        assert!(road_enters(&nodes, &[way(7, 1, &[1, 2])], &next));
        // A way whose only node in nextland lies beyond the buffer does not.
        assert!(!road_enters(&nodes, &[way(8, 1, &[1, 3])], &next));
        // A node in the buffer and in nextland that no way uses does not.
        assert!(!road_enters(&nodes, &[way(9, 1, &[1])], &next));
    }

    #[test]
    fn joined_extracts_keep_the_region_extract_copy_and_recount_missing_nodes() {
        let own = PbfExtract {
            nodes: vec![node(1, -72.6, 44.1, true), node(2, -72.51, 44.1, true)],
            ways: vec![way(10, 3, &[1, 2, 3])],
            missing_node_refs: 1,
            undecodable_tag_elements: 1,
            passes: 2,
        };
        let mut n2 = node(2, -72.51, 44.1, true);
        n2.version = Some(9);
        let more = PbfExtract {
            nodes: vec![n2, node(3, -72.49, 44.1, true), node(4, -72.47, 44.1, true)],
            ways: vec![way(10, 9, &[1, 2, 3]), way(11, 1, &[3, 4, 5])],
            missing_node_refs: 1,
            undecodable_tag_elements: 0,
            passes: 3,
        };
        let j = join_extracts(own, vec![more]);
        let ids: Vec<i64> = j.nodes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4]);
        assert_eq!(j.nodes[1].version, Some(1), "the region extract's node 2");
        let ways: Vec<(i64, Option<i32>)> = j.ways.iter().map(|w| (w.id, w.version)).collect();
        assert_eq!(ways, vec![(10, Some(3)), (11, Some(1))]);
        // Node 3, missing from the region's extract, came from the
        // neighbor; node 5 is missing from both.
        assert_eq!(j.missing_node_refs, 1);
        assert_eq!((j.passes, j.undecodable_tag_elements), (5, 1));
    }

    pub(crate) fn two_state_counties() -> Boundaries {
        let mut b = corner_boundaries();
        let mut east = b.features[0].clone();
        east.geoid = "33019".into();
        for point in &mut east.rings[0].points {
            point.lon += 0.3;
        }
        b.features.insert(0, east);
        b
    }

    #[test]
    fn coverage_requires_every_state_and_only_splits_when_smaller() {
        let mut all = parse_geofabrik_index(&neighbor_catalog("west", "east")).unwrap();
        let mut bounds = two_state_counties();
        let select = |all: &[GeofabrikExtract], b: &Boundaries| {
            let shape = RegionShape::from_boundaries(b, 0.).unwrap();
            choose_extracts(all, b, &shape)
                .map(|(files, _)| files.iter().map(|e| e.id.clone()).collect::<Vec<_>>())
        };
        assert_eq!(
            select(&all, &bounds).unwrap(),
            ["us/nextland", "us/testland"]
        );
        all.reverse();
        bounds.features.reverse();
        assert_eq!(
            select(&all, &bounds).unwrap(),
            ["us/nextland", "us/testland"]
        );
        let mut without_parent = all.clone();
        without_parent.retain(|e| e.id != "north-america");
        assert_eq!(
            select(&without_parent, &bounds).unwrap(),
            ["us/nextland", "us/testland"]
        );
        without_parent.retain(|e| e.id != "us/nextland");
        assert!(select(&without_parent, &bounds).is_none());
        let mut one_state = bounds.clone();
        one_state.features[1].geoid = "50009".into();
        assert_eq!(select(&all, &one_state).unwrap(), ["north-america"]);
        all.iter_mut()
            .find(|e| e.id == "us/nextland")
            .unwrap()
            .area_m2 = 1e17;
        assert_eq!(select(&all, &bounds).unwrap(), ["north-america"]);
    }

    #[test]
    fn separate_state_files_supply_disconnected_roads_and_unique_lots_offline() {
        use crate::fetch::tests::{Script, ok};
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("osm-multistate");
        let west = "https://h.test/us/testland-latest.osm.pbf";
        let east = "https://h.test/us/nextland-latest.osm.pbf";
        let lot = |name| vec![("amenity", "parking"), ("park_ride", "yes"), ("name", name)];
        let road = |id, a, b| TWay {
            id,
            version: 1,
            refs: vec![a, b],
            tags: vec![("highway", "primary")],
        };
        let e = build_pbf(
            Some(TS),
            &[n(1, -72.36, 44.1, lot("East")), n(2, -72.30, 44.1, vec![])],
            &[],
            &[road(101, 1, 2)],
        );
        let w = build_pbf(
            Some(TS + 3600),
            &[
                n(1, -72.36, 44.1, lot("Other copy")),
                n(3, -72.66, 44.1, lot("West")),
                n(4, -72.61, 44.1, vec![]),
            ],
            &[],
            &[road(102, 3, 4)],
        );
        let script = Script::new(vec![
            ok(200, vec![], neighbor_catalog(west, east).as_bytes()),
            ok(200, vec![], &e),
            ok(
                200,
                vec![],
                format!("{}  nextland-latest.osm.pbf\n", md5::md5_hex(&e)).as_bytes(),
            ),
            ok(200, vec![], &w),
            ok(
                200,
                vec![],
                format!("{}  testland-latest.osm.pbf\n", md5::md5_hex(&w)).as_bytes(),
            ),
        ]);
        let (r, b) = (test_region(), two_state_counties());
        let opts = OsmOptions {
            buffer_m: 0.,
            ..OsmOptions::default()
        };
        let mut s = session(&script, &root, NetworkMode::Online);
        let poly = RegionShape::from_boundaries(&b, 0.).unwrap();
        let forced = s
            .geofabrik_extract_for(&b, &poly, Some("north-america"))
            .unwrap();
        assert_eq!(forced.primary.id, "north-america");
        assert!(forced.additional.is_empty());
        s.set_mode(NetworkMode::Offline);
        let Err(DataError::MissingFromCache { items }) = s.osm_network_in(&r, &b, &opts) else {
            panic!("offline planning must list both required files")
        };
        assert_eq!(
            items.iter().map(|f| f.url.as_str()).collect::<Vec<_>>(),
            [east, west]
        );
        s.set_mode(NetworkMode::Online);
        let d = s.osm_network_in(&r, &b, &opts).unwrap();
        assert_eq!(d.source.extract_id, "us/nextland");
        assert!(d.source.extract_method.contains("us/testland"));
        assert_eq!(d.ways.iter().map(|w| w.id).collect::<Vec<_>>(), [101, 102]);
        assert_eq!(
            d.nodes.iter().map(|n| n.id).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(d.missing_node_refs, 0);
        assert_eq!(script.requests().len(), 5);
        let mut offline = session(&script, &root, NetworkMode::Offline);
        assert_eq!(offline.osm_network_in(&r, &b, &opts).unwrap(), d);
        let lots = offline.park_and_ride_in(&r, &b, &opts).unwrap();
        assert_eq!(
            lots.lots
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>(),
            ["East", "West"]
        );
        assert_eq!(offline.stats().requests, 0);
        let rec = offline
            .ledger()
            .records_for("osm-geofabrik-us-testland")
            .next()
            .unwrap();
        assert!(d.source.extract_method.contains(&rec.sha256));
        // A cached regional file alone cannot stand in for the second state.
        std::fs::remove_file(root.join(&rec.cache_path)).unwrap();
        let Err(DataError::MissingFromCache { items }) = offline.osm_network_in(&r, &b, &opts)
        else {
            panic!("a missing required source must invalidate the regional cache")
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].url, west);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_road_across_the_state_line_brings_in_the_next_extract() {
        use crate::fetch::tests::{Script, ok};
        use crate::provenance::CacheStatus;
        use crate::session::tests::{session, temp_dir};
        let root = temp_dir("osm-neighbors");
        let own_url = "https://h.test/us/testland-latest.osm.pbf";
        let next_url = "https://h.test/us/nextland-latest.osm.pbf";
        let tn = |id, lon, lat| n(id, lon, lat, vec![]);
        // The region's extract keeps the crossing way whole, to node 3 just
        // past the line, where it ends.
        let own_pbf = build_pbf(
            Some(TS),
            &[tn(1, -72.6, 44.1), tn(2, -72.51, 44.1), tn(3, -72.49, 44.1)],
            &[],
            &[TWay {
                id: 200,
                version: 3,
                refs: vec![1, 2, 3],
                tags: vec![("highway", "motorway"), ("ref", "I 84")],
            }],
        );
        // The next extract has the same way (a later version) and the road
        // that continues it, inside the buffer.
        let next_pbf = build_pbf(
            Some(TS + 3_600),
            &[
                tn(1, -72.6, 44.1),
                tn(2, -72.51, 44.1),
                tn(3, -72.49, 44.1),
                tn(4, -72.47, 44.1),
                tn(5, -72.47, 44.12),
            ],
            &[],
            &[
                TWay {
                    id: 200,
                    version: 4,
                    refs: vec![1, 2, 3],
                    tags: vec![("highway", "motorway"), ("ref", "I 84")],
                },
                TWay {
                    id: 201,
                    version: 1,
                    refs: vec![3, 4, 5],
                    tags: vec![("highway", "motorway"), ("ref", "I 84")],
                },
            ],
        );
        let script = Script::new(vec![
            ok(200, vec![], neighbor_catalog(own_url, next_url).as_bytes()),
            ok(200, vec![], &own_pbf),
            ok(
                200,
                vec![],
                format!("{}  testland-latest.osm.pbf\n", md5::md5_hex(&own_pbf)).as_bytes(),
            ),
            ok(200, vec![], &next_pbf),
            ok(
                200,
                vec![],
                format!("{}  nextland-latest.osm.pbf\n", md5::md5_hex(&next_pbf)).as_bytes(),
            ),
        ]);
        let (region, bounds) = (test_region(), corner_boundaries());
        let opts = OsmOptions::default();

        let mut s = session(&script, &root, NetworkMode::Online);
        let d = s.osm_network_in(&region, &bounds, &opts).unwrap();
        // Lakeland is a candidate, but no road crosses into it, so it is
        // never asked for: five requests in all.
        assert_eq!(s.stats().requests, 5);
        let urls: Vec<String> = script.requests().iter().map(|r| r.url.clone()).collect();
        assert!(!urls.iter().any(|u| u.contains("lakeland")), "{urls:?}");
        let ways: Vec<(i64, Option<i32>)> = d.ways.iter().map(|w| (w.id, w.version)).collect();
        assert_eq!(ways, vec![(200, Some(3)), (201, Some(1))]);
        let ids: Vec<i64> = d.nodes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        assert_eq!(d.source.extract_id, "us/testland");
        assert!(
            d.source.extract_method.contains("also from us/nextland"),
            "{}",
            d.source.extract_method
        );
        let l = s.ledger();
        let rec = |id: &str| l.records_for(id).next().cloned();
        assert_eq!(
            rec("osm-geofabrik-us-nextland").map(|r| r.cache_status),
            Some(CacheStatus::Downloaded)
        );
        assert!(rec("osm-geofabrik-us-lakeland").is_none());
        let texts: Vec<&str> = l.notices.iter().map(|x| x.message.as_str()).collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("cross into us/nextland") && t.contains("read from that")),
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|t| t.contains("us/lakeland extract covers part of it")
                    && t.contains("not read")),
            "{texts:?}"
        );

        // A second session reads the cached file and asks for nothing.
        let mut s2 = session(&script, &root, NetworkMode::Online);
        assert_eq!(s2.osm_network_in(&region, &bounds, &opts).unwrap(), d);
        assert_eq!(s2.stats().requests, 0);
        let mut s3 = session(&script, &root, NetworkMode::Offline);
        assert_eq!(s3.osm_network_in(&region, &bounds, &opts).unwrap(), d);

        // Offline without the neighbor's file, the run names it.
        std::fs::remove_dir_all(root.join("osm-region")).unwrap();
        std::fs::remove_dir_all(root.join("osm-geofabrik-us-nextland")).unwrap();
        let mut s4 = session(&script, &root, NetworkMode::Offline);
        let e = s4.osm_network_in(&region, &bounds, &opts).unwrap_err();
        assert!(matches!(e, DataError::MissingFromCache { .. }), "{e}");
        assert!(e.to_string().contains("us/nextland"), "{e}");
        std::fs::remove_dir_all(&root).ok();
    }
}

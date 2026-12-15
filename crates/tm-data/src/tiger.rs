//! TIGER/Line boundaries: national counties, and tracts and block groups by
//! state, filtered to a region. Coordinates are kept exactly as published:
//! NAD83 geographic longitude and latitude in decimal degrees (EPSG:4269).

use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shapefile::dbase::{self, FieldValue};

use crate::county_change::{CodeCrosswalk, with_crosswalk};
use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta, Severity};
use crate::region::{LonLat, Region};
use crate::session::{DataSession, FileSpec};
use crate::vintage::{VintageChoice, YearChoice};

const TIGER_ROOT: &str = "https://www2.census.gov/geo/tiger/";

/// The coordinate system of every TIGER/Line geometry this module returns.
pub const TIGER_COORDINATES: &str = "NAD83 geographic coordinates (EPSG:4269): longitude and latitude in \
     decimal degrees, exactly as published in TIGER/Line. Not projected and not converted to WGS84.";

/// Which TIGER/Line layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TigerLayer {
    County,
    Tract,
    BlockGroup,
    /// 2020 tabulation blocks (`TABBLOCK20`), which carry the 2020 Census
    /// population and housing unit counts. Their field names end in `20`.
    Block,
}

impl TigerLayer {
    fn folder(self) -> &'static str {
        match self {
            TigerLayer::County => "COUNTY",
            TigerLayer::Tract => "TRACT",
            TigerLayer::BlockGroup => "BG",
            TigerLayer::Block => "TABBLOCK20",
        }
    }
    fn suffix(self) -> &'static str {
        match self {
            TigerLayer::County => "county",
            TigerLayer::Tract => "tract",
            TigerLayer::BlockGroup => "bg",
            TigerLayer::Block => "tabblock20",
        }
    }
    fn plural(self) -> &'static str {
        match self {
            TigerLayer::County => "counties",
            TigerLayer::Tract => "census tracts",
            TigerLayer::BlockGroup => "block groups",
            TigerLayer::Block => "2020 census blocks",
        }
    }
}

/// The field a TIGER/Line attribute table uses for `base`: the plain name
/// (`GEOID`) if present, otherwise the 2020-suffixed name (`GEOID20`) that the
/// `TABBLOCK20` files use.
fn field_name(fields: &[String], base: &str) -> String {
    if fields.iter().any(|f| f == base) {
        return base.to_string();
    }
    let suffixed = format!("{base}20");
    if fields.contains(&suffixed) {
        suffixed
    } else {
        base.to_string()
    }
}

/// One 2020 census block from a `TABBLOCK20` file, without its polygon.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockRecord {
    /// 15-digit block GEOID (`GEOID20`).
    pub geoid: String,
    pub land_area_m2: i64,
    pub water_area_m2: i64,
    /// Census internal point (`INTPTLON20`, `INTPTLAT20`), NAD83 degrees.
    pub internal_point: LonLat,
    /// 2020 Census population (`POP20`).
    pub population: i64,
    /// 2020 Census housing units (`HOUSING20`).
    pub housing_units: i64,
    /// 2020 urban/rural flag (`UR20`): `U`, `R`, or empty.
    pub urban_rural: String,
}

/// 2020 census blocks for a region, attributes only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlockTable {
    /// The TIGER/Line release year the file came from. The blocks and their
    /// counts are from the 2020 Census whatever the release year.
    pub year: u16,
    /// Always [`TIGER_COORDINATES`].
    pub coordinates: String,
    /// Sorted by GEOID.
    pub blocks: Vec<BlockRecord>,
}

impl BlockTable {
    pub fn total_population(&self) -> i64 {
        self.blocks.iter().map(|b| b.population).sum()
    }
    pub fn total_housing_units(&self) -> i64 {
        self.blocks.iter().map(|b| b.housing_units).sum()
    }
}

/// Reads the attribute table of a `TABBLOCK20` zip, keeping blocks whose
/// GEOID passes `keep`. Only the `.dbf` member is read, so no polygon is
/// decoded. Every kept block must carry `POP20` and `HOUSING20`.
pub fn read_tiger_block_zip(path: &Path, keep: &dyn Fn(&str) -> bool) -> Result<Vec<BlockRecord>> {
    read_tiger_block_zip_recoded(path, &CodeCrosswalk::none(), keep)
}

/// Adds together neighboring blocks of a list sorted by current code and
/// then by 2020 code, where two 2020 blocks take one current code. Counts
/// and areas are summed. The internal point and the urban flag come from
/// the block with the larger area (land and water), or the first in 2020
/// code order when the areas are equal.
fn add_blocks_with_one_code(blocks: Vec<BlockRecord>) -> Vec<BlockRecord> {
    let mut out: Vec<BlockRecord> = Vec::with_capacity(blocks.len());
    // Area of the block whose point the last entry of `out` carries.
    let mut point_area = 0i64;
    for b in blocks {
        let area = b.land_area_m2.saturating_add(b.water_area_m2);
        match out.last_mut() {
            Some(first) if first.geoid == b.geoid => {
                first.land_area_m2 += b.land_area_m2;
                first.water_area_m2 += b.water_area_m2;
                first.population += b.population;
                first.housing_units += b.housing_units;
                if area > point_area {
                    first.internal_point = b.internal_point;
                    first.urban_rural = b.urban_rural;
                    point_area = area;
                }
            }
            _ => {
                point_area = area;
                out.push(b);
            }
        }
    }
    out
}

/// Reads a `TABBLOCK20` zip like [`read_tiger_block_zip`], converting each
/// block's 2020 code to its current code with `xw` before `keep` sees it.
/// The records carry the current code. Blocks that take the same current
/// code are added together.
pub fn read_tiger_block_zip_recoded(
    path: &Path,
    xw: &CodeCrosswalk,
    keep: &dyn Fn(&str) -> bool,
) -> Result<Vec<BlockRecord>> {
    let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(f)).map_err(|e| zip_err(path, e))?;
    let names = crate::archive::member_names(&zip);
    let dbf_name = names
        .iter()
        .find(|n| n.to_ascii_lowercase().ends_with(".dbf"))
        .cloned()
        .ok_or_else(|| zip_err(path, "no .dbf file inside"))?;
    let mut dbf = Vec::new();
    zip.by_name(&dbf_name)
        .map_err(|e| zip_err(path, e))?
        .read_to_end(&mut dbf)
        .map_err(|e| zip_err(path, e))?;
    let mut dbr = dbase::Reader::new(Cursor::new(dbf)).map_err(|e| zip_err(path, e))?;
    let fields: Vec<String> = dbr.fields().iter().map(|f| f.name().to_string()).collect();
    let f_geoid = field_name(&fields, "GEOID");
    for need in [&f_geoid, "POP20", "HOUSING20"] {
        if !fields.iter().any(|f| f == need) {
            return Err(zip_err(
                path,
                format!("the block attribute table has no {need} field"),
            ));
        }
    }
    let (f_aland, f_awater) = (field_name(&fields, "ALAND"), field_name(&fields, "AWATER"));
    let (f_lat, f_lon) = (
        field_name(&fields, "INTPTLAT"),
        field_name(&fields, "INTPTLON"),
    );
    let f_ur = field_name(&fields, "UR");
    let records = dbr.read().map_err(|e| zip_err(path, e))?;
    let text_of = |rec: &dbase::Record, name: &str| -> String {
        match rec.get(name) {
            Some(FieldValue::Character(Some(s))) => s.trim().to_string(),
            _ => String::new(),
        }
    };
    // Each kept block with its 2020 code, which orders blocks that share a
    // current code.
    let mut out: Vec<(String, BlockRecord)> = Vec::new();
    for rec in &records {
        let geoid_2020 = text_of(rec, &f_geoid);
        let geoid = xw
            .block(&geoid_2020)
            .map_err(|e| zip_err(path, e))?
            .into_owned();
        if !keep(&geoid) {
            continue;
        }
        let int_of = |name: &str| -> Result<i64> {
            match rec.get(name).map(attr) {
                Some(AttrValue::Integer(v)) => Ok(v),
                Some(AttrValue::Null) | None => Ok(0),
                Some(other) => Err(zip_err(
                    path,
                    format!("block {geoid}: {name} is not an integer: {other:?}"),
                )),
            }
        };
        let deg = |name: &str| -> Result<f64> {
            text_of(rec, name)
                .parse::<f64>()
                .map_err(|_| zip_err(path, format!("block {geoid}: {name} is not a coordinate")))
        };
        let block = BlockRecord {
            land_area_m2: int_of(&f_aland)?,
            water_area_m2: int_of(&f_awater)?,
            internal_point: LonLat {
                lon: deg(&f_lon)?,
                lat: deg(&f_lat)?,
            },
            population: int_of("POP20")?,
            housing_units: int_of("HOUSING20")?,
            urban_rural: text_of(rec, &f_ur),
            geoid,
        };
        out.push((geoid_2020, block));
    }
    out.sort_by(|a, b| (&a.1.geoid, &a.0).cmp(&(&b.1.geoid, &b.0)));
    let out: Vec<BlockRecord> = out.into_iter().map(|(_, b)| b).collect();
    Ok(if xw.is_empty() {
        out
    } else {
        add_blocks_with_one_code(out)
    })
}

/// A dBase attribute value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AttrValue {
    Text(String),
    /// A numeric field with no fractional part, kept as an exact integer.
    Integer(i64),
    Number(f64),
    Null,
}

/// One polygon ring.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ring {
    /// True for an outer ring, false for a hole.
    pub exterior: bool,
    pub points: Vec<LonLat>,
}

/// One boundary feature.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    pub geoid: String,
    /// Legal/statistical name with description (NAMELSAD), for example
    /// "Block Group 1".
    pub name: String,
    pub land_area_m2: i64,
    pub water_area_m2: i64,
    /// Census internal point, NAD83 degrees.
    pub internal_point: LonLat,
    /// Polygon rings in NAD83 degrees as published. A multipart polygon has
    /// several exterior rings.
    pub rings: Vec<Ring>,
    /// Every dBase attribute, in the file's field order.
    pub attributes: Vec<(String, AttrValue)>,
}

impl Feature {
    pub fn attribute(&self, name: &str) -> Option<&AttrValue> {
        self.attributes
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }
}

/// Boundaries for a region.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Boundaries {
    pub layer: TigerLayer,
    pub year: u16,
    /// Always [`TIGER_COORDINATES`].
    pub coordinates: String,
    /// The `.prj` text from the first file read.
    pub prj: String,
    /// Sorted by GEOID.
    pub features: Vec<Feature>,
}

/// Deletes a temporary file when dropped.
struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn zip_err(file: &Path, e: impl std::fmt::Display) -> DataError {
    DataError::parse(file.display().to_string(), e.to_string())
}

fn attr(v: &FieldValue) -> AttrValue {
    match v {
        FieldValue::Character(Some(s)) | FieldValue::Memo(s) => AttrValue::Text(s.clone()),
        FieldValue::Numeric(Some(f)) | FieldValue::Double(f) | FieldValue::Currency(f) => {
            if f.fract() == 0.0 && f.abs() < 9.0e15 {
                AttrValue::Integer(*f as i64)
            } else {
                AttrValue::Number(*f)
            }
        }
        FieldValue::Float(Some(f)) => AttrValue::Number(*f as f64),
        FieldValue::Integer(i) => AttrValue::Integer(*i as i64),
        FieldValue::Logical(Some(b)) => AttrValue::Text(if *b { "T" } else { "F" }.into()),
        FieldValue::Character(None)
        | FieldValue::Numeric(None)
        | FieldValue::Float(None)
        | FieldValue::Logical(None)
        | FieldValue::Date(None) => AttrValue::Null,
        other => AttrValue::Text(format!("{other:?}")),
    }
}

/// Reads the polygons in a TIGER/Line zip whose GEOID passes `keep`.
/// Returns the `.prj` text and the features in file order.
pub fn read_tiger_zip(path: &Path, keep: &dyn Fn(&str) -> bool) -> Result<(String, Vec<Feature>)> {
    let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(f)).map_err(|e| zip_err(path, e))?;
    let names = crate::archive::member_names(&zip);
    let find = |ext: &str| {
        names
            .iter()
            .find(|n| n.to_ascii_lowercase().ends_with(ext))
            .cloned()
            .ok_or_else(|| zip_err(path, format!("no {ext} file inside")))
    };
    let (shp_name, shx_name, dbf_name) = (find(".shp")?, find(".shx")?, find(".dbf")?);
    let mut read_member = |name: &str| -> Result<Vec<u8>> {
        let mut m = zip.by_name(name).map_err(|e| zip_err(path, e))?;
        let mut v = Vec::new();
        m.read_to_end(&mut v).map_err(|e| zip_err(path, e))?;
        Ok(v)
    };
    let dbf = read_member(&dbf_name)?;
    let shx = read_member(&shx_name)?;
    let prj = match find(".prj") {
        Ok(n) => String::from_utf8_lossy(&read_member(&n)?).into_owned(),
        Err(_) => String::new(),
    };

    let mut dbr = dbase::Reader::new(Cursor::new(dbf)).map_err(|e| zip_err(path, e))?;
    let fields: Vec<String> = dbr.fields().iter().map(|f| f.name().to_string()).collect();
    let records = dbr.read().map_err(|e| zip_err(path, e))?;
    // Block files name their fields GEOID20, ALAND20, and so on.
    let f_geoid = field_name(&fields, "GEOID");
    let (f_aland, f_awater) = (field_name(&fields, "ALAND"), field_name(&fields, "AWATER"));
    let (f_lat, f_lon) = (
        field_name(&fields, "INTPTLAT"),
        field_name(&fields, "INTPTLON"),
    );
    let (f_namelsad, f_name) = (field_name(&fields, "NAMELSAD"), field_name(&fields, "NAME"));
    if !fields.contains(&f_geoid) {
        return Err(zip_err(path, "the attribute table has no GEOID field"));
    }
    let text_of = |rec: &dbase::Record, name: &str| -> String {
        match rec.get(name) {
            Some(FieldValue::Character(Some(s))) => s.trim().to_string(),
            _ => String::new(),
        }
    };
    let wanted: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, r)| keep(&text_of(r, &f_geoid)))
        .map(|(i, _)| i)
        .collect();
    if wanted.is_empty() {
        return Ok((prj, Vec::new()));
    }

    // Shape access needs Read + Seek, so the .shp member is extracted to a
    // temporary file beside the zip and removed afterwards.
    let tmp = TempFile(crate::fetch::part_path(&path.with_extension("shp")));
    {
        let mut m = zip.by_name(&shp_name).map_err(|e| zip_err(path, e))?;
        let mut out = File::create(&tmp.0).map_err(|e| DataError::io(&tmp.0, &e))?;
        std::io::copy(&mut m, &mut out).map_err(|e| DataError::io(&tmp.0, &e))?;
    }
    let shp = BufReader::new(File::open(&tmp.0).map_err(|e| DataError::io(&tmp.0, &e))?);
    let mut sr =
        shapefile::ShapeReader::with_shx(shp, Cursor::new(shx)).map_err(|e| zip_err(path, e))?;

    let mut out = Vec::with_capacity(wanted.len());
    for i in wanted {
        let rec = &records[i];
        let poly: shapefile::Polygon = sr
            .read_nth_shape_as(i)
            .ok_or_else(|| zip_err(path, format!("shape {i} is missing from the .shp file")))?
            .map_err(|e| zip_err(path, format!("shape {i}: {e}")))?;
        let rings = poly
            .rings()
            .iter()
            .map(|r| Ring {
                exterior: matches!(r, shapefile::PolygonRing::Outer(_)),
                points: r
                    .points()
                    .iter()
                    .map(|p| LonLat { lon: p.x, lat: p.y })
                    .collect(),
            })
            .collect();
        let attributes: Vec<(String, AttrValue)> = fields
            .iter()
            .map(|n| (n.clone(), rec.get(n).map(attr).unwrap_or(AttrValue::Null)))
            .collect();
        let int_of = |name: &str| -> Result<i64> {
            match rec.get(name).map(attr) {
                Some(AttrValue::Integer(v)) => Ok(v),
                Some(AttrValue::Null) | None => Ok(0),
                Some(other) => Err(zip_err(
                    path,
                    format!("{name} is not an integer: {other:?}"),
                )),
            }
        };
        let deg = |name: &str| -> Result<f64> {
            text_of(rec, name)
                .parse::<f64>()
                .map_err(|_| zip_err(path, format!("{name} is not a coordinate")))
        };
        let name = {
            let n = text_of(rec, &f_namelsad);
            if n.is_empty() {
                text_of(rec, &f_name)
            } else {
                n
            }
        };
        out.push(Feature {
            geoid: text_of(rec, &f_geoid),
            name,
            land_area_m2: int_of(&f_aland)?,
            water_area_m2: int_of(&f_awater)?,
            internal_point: LonLat {
                lon: deg(&f_lon)?,
                lat: deg(&f_lat)?,
            },
            rings,
            attributes,
        });
    }
    Ok((prj, out))
}

fn tiger_meta(layer: TigerLayer, y: u16, scope: &str, method: &str) -> DatasetMeta {
    DatasetMeta {
        title: format!("{y} TIGER/Line Shapefile, {} ({scope})", layer.plural()),
        publisher: CENSUS_PUBLISHER.into(),
        license: CENSUS_TERMS.into(),
        attribution: format!("Source: U.S. Census Bureau, {y} TIGER/Line Shapefiles."),
        vintage: y.to_string(),
        vintage_method: method.to_string(),
    }
}

impl DataSession {
    /// The newest TIGER/Line year with the layer for every state in the region.
    pub fn tiger_year(
        &mut self,
        layer: TigerLayer,
        region: &Region,
        year: YearChoice,
    ) -> Result<VintageChoice> {
        let states = region.states();
        self.discover_year(
            year,
            &format!("TIGER/Line {} for the region's states", layer.plural()),
            TIGER_ROOT,
            "TIGER",
            "/",
            |s, y| {
                let url = format!("{TIGER_ROOT}TIGER{y}/{}/", layer.folder());
                let l = match s.index_text(&url, "TIGER/Line layer listing", Expect::Html) {
                    Ok(l) => l,
                    Err(DataError::Http { status: 404, .. }) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let names = l.names();
                let wanted: Vec<String> = match layer {
                    TigerLayer::County => vec![format!("tl_{y}_us_county.zip")],
                    _ => states
                        .iter()
                        .map(|st| format!("tl_{y}_{}_{}.zip", st.code(), layer.suffix()))
                        .collect(),
                };
                let all = wanted.iter().all(|w| names.contains(w));
                Ok(all.then(|| format!("{} listed at {}", wanted.join(", "), l.describe())))
            },
        )
    }

    /// TIGER/Line boundaries for the region's counties, tracts, or block groups.
    pub fn tiger_boundaries(
        &mut self,
        layer: TigerLayer,
        region: &Region,
        year: YearChoice,
    ) -> Result<Boundaries> {
        let choice = self.tiger_year(layer, region, year)?;
        let y = choice.year;
        let specs: Vec<FileSpec> = match layer {
            TigerLayer::County => {
                let file_name = format!("tl_{y}_us_county.zip");
                vec![FileSpec {
                    dataset_id: "tiger-county-us".into(),
                    url: format!("{TIGER_ROOT}TIGER{y}/COUNTY/{file_name}"),
                    file_name,
                    with_key: false,
                    expect: Expect::Data,
                    label: format!("{y} county boundaries (national)"),
                    meta: tiger_meta(layer, y, "national", &choice.method),
                    checksum: None,
                }]
            }
            _ => region
                .states()
                .iter()
                .map(|st| {
                    let file_name = format!("tl_{y}_{}_{}.zip", st.code(), layer.suffix());
                    FileSpec {
                        dataset_id: format!("tiger-{}-{}", layer.suffix(), st.code()),
                        url: format!("{TIGER_ROOT}TIGER{y}/{}/{file_name}", layer.folder()),
                        file_name,
                        with_key: false,
                        expect: Expect::Data,
                        label: format!("{y} {} boundaries, {}", layer.plural(), st.name()),
                        meta: tiger_meta(layer, y, st.name(), &choice.method),
                        checksum: None,
                    }
                })
                .collect(),
        };
        let files = self.ensure_files(&specs)?;
        let mut prj = String::new();
        let mut features = Vec::new();
        for f in &files {
            let (p, mut feats) = read_tiger_zip(&f.path, &|g: &str| region.contains_geoid(g))?;
            if prj.is_empty() {
                prj = p;
            }
            features.append(&mut feats);
        }
        features.sort_by(|a, b| a.geoid.cmp(&b.geoid));
        Ok(Boundaries {
            layer,
            year: y,
            coordinates: TIGER_COORDINATES.to_string(),
            prj,
            features,
        })
    }

    /// 2020 census blocks in the region with their 2020 Census population and
    /// housing unit counts, land and water area, and internal point, read from
    /// the state `TABBLOCK20` files without decoding any polygon. Pass the
    /// year of the block-group boundaries in use, so both come from one
    /// release.
    ///
    /// The block codes (`GEOID20`) are 2020 Census codes whatever the
    /// release year. In Connecticut they keep the eight 2020 counties (09001
    /// to 09015), while block groups, tracts, and the ACS use the nine
    /// planning regions (09110 to 09190) that replaced them in 2022 (read
    /// from `tl_2026_09_tabblock20.zip` and `tl_2026_09_bg.zip` on
    /// 2026-11-15). Each block of such a state is returned under its
    /// current code, from [`DataSession::code_crosswalk`]: the current
    /// county, then the block's 2020 tract and block numbers. Its first 12
    /// digits are then a block group of the boundary file, as in every
    /// other state.
    pub fn tiger_blocks(&mut self, region: &Region, year: YearChoice) -> Result<BlockTable> {
        let layer = TigerLayer::Block;
        let choice = self.tiger_year(layer, region, year)?;
        let y = choice.year;
        let specs: Vec<FileSpec> = region
            .states()
            .iter()
            .map(|st| {
                let file_name = format!("tl_{y}_{}_{}.zip", st.code(), layer.suffix());
                FileSpec {
                    dataset_id: format!("tiger-{}-{}", layer.suffix(), st.code()),
                    url: format!("{TIGER_ROOT}TIGER{y}/{}/{file_name}", layer.folder()),
                    file_name,
                    with_key: false,
                    expect: Expect::Data,
                    label: format!("{y} 2020 census blocks, {}", st.name()),
                    meta: tiger_meta(layer, y, st.name(), &choice.method),
                    checksum: None,
                }
            })
            .collect();
        let files = self.ensure_files(&specs);
        let (files, xw) = with_crosswalk(files, self.code_crosswalk(region))?;
        let mut blocks = Vec::new();
        for f in &files {
            blocks.append(&mut read_tiger_block_zip_recoded(
                &f.path,
                &xw,
                &|g: &str| region.contains_geoid(g),
            )?);
        }
        blocks.sort_by(|a, b| a.geoid.cmp(&b.geoid));
        if let Some(note) = xw.shared_codes_notice(region) {
            self.add_notice("tiger-tabblock20", Severity::Info, note);
        }
        Ok(BlockTable {
            year: y,
            coordinates: TIGER_COORDINATES.to_string(),
            blocks,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Builds a small TIGER-like zip with three block-group polygons.
    pub(crate) fn synthetic_bg_zip(dir: &Path) -> PathBuf {
        square_zip(
            dir,
            "tl_2099_50_bg",
            &[
                ("500070001001", 123_456_789_012, 0, 44.5, -73.2, 0.01),
                ("500070001002", 2_000, 15, 44.6, -73.1, 0.01),
                ("500110001001", 9, 9, 44.9, -73.0, 0.01),
            ],
        )
    }

    /// One square of a synthetic boundary file: GEOID, ALAND, AWATER, the
    /// latitude and longitude of its south-west corner, and its side in
    /// degrees.
    pub(crate) type SquareRow = (&'static str, i64, i64, f64, f64, f64);

    /// Builds a TIGER-like boundary zip named `<stem>.zip` with one square
    /// polygon per row.
    pub(crate) fn square_zip(dir: &Path, stem: &str, rows: &[SquareRow]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let shp = dir.join(format!("{stem}.shp"));
        let tb = dbase::TableWriterBuilder::new()
            .add_character_field("STATEFP".try_into().unwrap(), 2)
            .add_character_field("COUNTYFP".try_into().unwrap(), 3)
            .add_character_field("GEOID".try_into().unwrap(), 12)
            .add_character_field("NAMELSAD".try_into().unwrap(), 13)
            .add_numeric_field("ALAND".try_into().unwrap(), 14, 0)
            .add_numeric_field("AWATER".try_into().unwrap(), 14, 0)
            .add_character_field("INTPTLAT".try_into().unwrap(), 11)
            .add_character_field("INTPTLON".try_into().unwrap(), 12);
        let mut w = shapefile::Writer::from_path(&shp, tb).unwrap();
        for &(geoid, aland, awater, lat, lon, side) in rows {
            let ring = vec![
                shapefile::Point::new(lon, lat),
                shapefile::Point::new(lon, lat + side),
                shapefile::Point::new(lon + side, lat + side),
                shapefile::Point::new(lon + side, lat),
                shapefile::Point::new(lon, lat),
            ];
            let poly = shapefile::Polygon::new(shapefile::PolygonRing::Outer(ring));
            let mut rec = dbase::Record::default();
            rec.insert(
                "STATEFP".into(),
                FieldValue::Character(Some(geoid[..2].into())),
            );
            rec.insert(
                "COUNTYFP".into(),
                FieldValue::Character(Some(geoid[2..5].into())),
            );
            rec.insert("GEOID".into(), FieldValue::Character(Some(geoid.into())));
            rec.insert(
                "NAMELSAD".into(),
                FieldValue::Character(Some("Block Group 1".into())),
            );
            rec.insert("ALAND".into(), FieldValue::Numeric(Some(aland as f64)));
            rec.insert("AWATER".into(), FieldValue::Numeric(Some(awater as f64)));
            rec.insert(
                "INTPTLAT".into(),
                FieldValue::Character(Some(format!("+{lat:.7}"))),
            );
            rec.insert(
                "INTPTLON".into(),
                FieldValue::Character(Some(format!("{lon:.7}"))),
            );
            w.write_shape_and_record(&poly, &rec).unwrap();
        }
        drop(w);
        let zpath = dir.join(format!("{stem}.zip"));
        let mut zw = zip::ZipWriter::new(File::create(&zpath).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for ext in ["shp", "shx", "dbf"] {
            zw.start_file(format!("{stem}.{ext}"), opts).unwrap();
            zw.write_all(&std::fs::read(shp.with_extension(ext)).unwrap())
                .unwrap();
        }
        zw.start_file(format!("{stem}.shp.iso.xml"), opts).unwrap();
        zw.write_all(b"<xml/>").unwrap();
        zw.start_file(format!("{stem}.prj"), opts).unwrap();
        zw.write_all(b"GEOGCS[\"GCS_North_American_1983\"]")
            .unwrap();
        zw.finish().unwrap();
        zpath
    }

    /// One block of a synthetic block file: GEOID20, UR20, ALAND20,
    /// AWATER20, latitude, longitude, HOUSING20, POP20.
    type BlockRow = (&'static str, &'static str, i64, i64, f64, f64, i64, i64);

    /// Builds a small TABBLOCK20-like zip with 2020-suffixed field names.
    pub(crate) fn synthetic_block_zip(dir: &Path) -> PathBuf {
        block_zip_of(
            dir,
            &[
                ("500070001001001", "U", 5_000, 0, 44.5, -73.2, 10, 25),
                ("500070001001000", "R", 9_000_000_000, 7, 44.6, -73.1, 0, 0),
                ("500110001001000", "R", 9, 9, 44.9, -73.0, 3, 4),
            ],
        )
    }

    /// Builds a TABBLOCK20-like zip from the given blocks, in the given order.
    fn block_zip_of(dir: &Path, rows: &[BlockRow]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let shp = dir.join("tl_2099_50_tabblock20.shp");
        let tb = dbase::TableWriterBuilder::new()
            .add_character_field("GEOID20".try_into().unwrap(), 15)
            .add_character_field("UR20".try_into().unwrap(), 1)
            .add_numeric_field("ALAND20".try_into().unwrap(), 14, 0)
            .add_numeric_field("AWATER20".try_into().unwrap(), 14, 0)
            .add_character_field("INTPTLAT20".try_into().unwrap(), 11)
            .add_character_field("INTPTLON20".try_into().unwrap(), 12)
            .add_numeric_field("HOUSING20".try_into().unwrap(), 12, 0)
            .add_numeric_field("POP20".try_into().unwrap(), 12, 0);
        let mut w = shapefile::Writer::from_path(&shp, tb).unwrap();
        for &(geoid, ur, aland, awater, lat, lon, hu, pop) in rows {
            let ring = vec![
                shapefile::Point::new(lon, lat),
                shapefile::Point::new(lon, lat + 0.001),
                shapefile::Point::new(lon + 0.001, lat + 0.001),
                shapefile::Point::new(lon, lat),
            ];
            let poly = shapefile::Polygon::new(shapefile::PolygonRing::Outer(ring));
            let mut rec = dbase::Record::default();
            rec.insert("GEOID20".into(), FieldValue::Character(Some(geoid.into())));
            rec.insert("UR20".into(), FieldValue::Character(Some(ur.into())));
            rec.insert("ALAND20".into(), FieldValue::Numeric(Some(aland as f64)));
            rec.insert("AWATER20".into(), FieldValue::Numeric(Some(awater as f64)));
            rec.insert(
                "INTPTLAT20".into(),
                FieldValue::Character(Some(format!("+{lat:.7}"))),
            );
            rec.insert(
                "INTPTLON20".into(),
                FieldValue::Character(Some(format!("{lon:.7}"))),
            );
            rec.insert("HOUSING20".into(), FieldValue::Numeric(Some(hu as f64)));
            rec.insert("POP20".into(), FieldValue::Numeric(Some(pop as f64)));
            w.write_shape_and_record(&poly, &rec).unwrap();
        }
        drop(w);
        let zpath = dir.join("tl_2099_50_tabblock20.zip");
        let mut zw = zip::ZipWriter::new(File::create(&zpath).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for ext in ["shp", "shx", "dbf"] {
            zw.start_file(format!("tl_2099_50_tabblock20.{ext}"), opts)
                .unwrap();
            zw.write_all(&std::fs::read(shp.with_extension(ext)).unwrap())
                .unwrap();
        }
        zw.finish().unwrap();
        zpath
    }

    #[test]
    fn reads_block_attributes_with_suffixed_fields() {
        let dir = crate::session::tests::temp_dir("tiger-block");
        let z = synthetic_block_zip(&dir);
        let blocks = read_tiger_block_zip(&z, &|g: &str| g.starts_with("50007")).unwrap();
        assert_eq!(blocks.len(), 2);
        // Sorted by GEOID, not file order.
        assert_eq!(blocks[0].geoid, "500070001001000");
        assert_eq!(blocks[0].land_area_m2, 9_000_000_000);
        assert_eq!(blocks[0].water_area_m2, 7);
        assert_eq!(blocks[1].population, 25);
        assert_eq!(blocks[1].housing_units, 10);
        assert_eq!(blocks[1].urban_rural, "U");
        assert_eq!(
            blocks[1].internal_point,
            LonLat {
                lon: -73.2,
                lat: 44.5
            }
        );
        let t = BlockTable {
            year: 2099,
            coordinates: TIGER_COORDINATES.into(),
            blocks,
        };
        assert_eq!((t.total_population(), t.total_housing_units()), (25, 10));
        // The polygon reader resolves the same suffixed names.
        let (_, feats) = read_tiger_zip(&z, &|g: &str| g.starts_with("50011")).unwrap();
        assert_eq!(feats.len(), 1);
        assert_eq!(feats[0].geoid, "500110001001000");
        assert_eq!(feats[0].land_area_m2, 9);
        // A block-group file has no POP20, so the block reader refuses it.
        let bg = synthetic_bg_zip(&dir.join("bg"));
        let e = read_tiger_block_zip(&bg, &|_| true)
            .unwrap_err()
            .to_string();
        assert!(e.contains("POP20"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn blocks_of_a_changed_state_are_read_by_current_county() {
        let dir = crate::session::tests::temp_dir("tiger-block-ct");
        // As published: 2020 blocks under Connecticut's former counties.
        let z = block_zip_of(
            &dir,
            &[
                ("090159003001000", "R", 700, 0, 41.5, -71.9, 30, 67),
                ("090159001001001", "R", 2_000, 5, 41.9, -71.9, 8, 20),
                ("090119901000005", "", 0, 38_452_894, 41.2, -72.2, 0, 0),
                ("090139002001000", "R", 500, 0, 41.9, -72.2, 1, 3),
                ("090079901000005", "", 0, 4_440, 41.25, -72.4, 0, 0),
                ("090159001001000", "U", 1_000, 0, 41.8, -71.9, 4, 10),
                ("090079901000006", "", 0, 10, 41.26, -72.4, 0, 0),
                ("090119901000007", "", 0, 20, 41.3, -72.0, 0, 0),
            ],
        );
        let xw = crate::county_change::tests::sample();
        let read = |xw: &CodeCrosswalk, county: &'static str| {
            read_tiger_block_zip_recoded(&z, xw, &|g: &str| g.starts_with(county)).unwrap()
        };
        // Planning region 09150: blocks of former counties 09013 and 09015
        // under their current codes, in current code order.
        let b = read(&xw, "09150");
        let codes: Vec<&str> = b.iter().map(|x| x.geoid.as_str()).collect();
        assert_eq!(
            codes,
            ["091509001001000", "091509001001001", "091509002001000"]
        );
        assert_eq!(b.iter().map(|x| x.population).sum::<i64>(), 33);
        assert_eq!(b.iter().map(|x| x.housing_units).sum::<i64>(), 13);
        assert_eq!((b[0].urban_rural.as_str(), b[0].land_area_m2), ("U", 1_000));
        // The rest of former county 09015 is in the planning region next door.
        let next = read(&xw, "09180");
        assert_eq!(next.len(), 2);
        assert_eq!(next[0].geoid, "091809003001000");
        assert_eq!(next[0].population, 67);
        // Two 2020 blocks with one current code are added together, and the
        // point comes from the larger one.
        let water = read(&xw, "09130");
        assert_eq!(water.len(), 2);
        assert_eq!(water[0].geoid, "091309901000005");
        assert_eq!(water[0].water_area_m2, 38_452_894 + 4_440);
        assert_eq!(
            water[0].internal_point,
            LonLat {
                lon: -72.2,
                lat: 41.2
            }
        );
        assert_eq!(water[1].geoid, "091309901000006");
        // Every block is in one current county: nothing is lost.
        assert_eq!(read(&xw, "09").len(), 7);

        // Without the crosswalk the planning region matches no block: the
        // zero-block build reviewers saw.
        assert!(read(&CodeCrosswalk::none(), "09150").is_empty());
        assert_eq!(read(&CodeCrosswalk::none(), "09015").len(), 3);

        // A block the crosswalk does not list stops the read.
        let mut short = CodeCrosswalk::none();
        short
            .add_state("09", [("090159003001000".to_string(), "09180".to_string())])
            .unwrap();
        let e = read_tiger_block_zip_recoded(&z, &short, &|_| true)
            .unwrap_err()
            .to_string();
        assert!(e.contains("is not in the block crosswalk"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// With an empty cache and no network, a region in a state whose
    /// county codes changed is told about the block file and the
    /// crosswalk at once, so a plan of what to download counts both.
    #[test]
    fn an_empty_cache_lists_the_block_file_and_the_crosswalk_together() {
        use crate::cache::NetworkMode;
        use crate::fetch::tests::Script;
        use crate::region::CountyFips;
        let root = crate::session::tests::temp_dir("tiger-block-plan");
        let missing = |state: &str, county: &str| {
            let region = Region::new("t", [CountyFips::new(state, county).unwrap()]).unwrap();
            let mut s =
                crate::session::tests::session(&Script::new(vec![]), &root, NetworkMode::Offline);
            match s.tiger_blocks(&region, YearChoice::Year(2099)) {
                Err(DataError::MissingFromCache { items }) => {
                    items.into_iter().map(|i| i.what).collect::<Vec<_>>()
                }
                other => panic!("expected missing files, got {other:?}"),
            }
        };
        assert_eq!(
            missing("09", "150"),
            [
                "2099 TIGER/Line Shapefile, 2020 census blocks (Connecticut) (tl_2099_09_tabblock20.zip)",
                "LODES version file for Connecticut"
            ]
        );
        // Vermont needs no crosswalk.
        assert_eq!(
            missing("50", "007"),
            ["2099 TIGER/Line Shapefile, 2020 census blocks (Vermont) (tl_2099_50_tabblock20.zip)"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn blocks_with_one_code_keep_the_point_of_the_larger_and_then_the_first() {
        let block = |geoid: &str, land: i64, lon: f64| BlockRecord {
            geoid: geoid.into(),
            land_area_m2: land,
            water_area_m2: 1,
            internal_point: LonLat { lon, lat: 41.0 },
            population: 2,
            housing_units: 1,
            urban_rural: "R".into(),
        };
        let out = add_blocks_with_one_code(vec![
            block("a", 5, 1.0),
            block("a", 9, 2.0),
            block("a", 9, 3.0),
            block("b", 1, 4.0),
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].land_area_m2, out[0].water_area_m2), (23, 3));
        assert_eq!((out[0].population, out[0].housing_units), (6, 3));
        // The larger block's point; of two equal blocks, the first.
        assert_eq!(out[0].internal_point.lon, 2.0);
        assert_eq!(out[1].internal_point.lon, 4.0);
    }

    /// Rewrites the uncompressed size a zip's central directory declares for
    /// the member whose name ends in `ext`.
    fn declare_size(zip_path: &Path, ext: &str, change: impl Fn(u32) -> u32) {
        let mut z = std::fs::read(zip_path).unwrap();
        let mut at = 0;
        let mut done = false;
        while let Some(i) = z[at..].windows(4).position(|w| w == b"PK\x01\x02") {
            let e = at + i;
            let name_len = u16::from_le_bytes([z[e + 28], z[e + 29]]) as usize;
            let name = String::from_utf8_lossy(&z[e + 46..e + 46 + name_len]).into_owned();
            if name.ends_with(ext) {
                let size = u32::from_le_bytes(z[e + 24..e + 28].try_into().unwrap());
                z[e + 24..e + 28].copy_from_slice(&change(size).to_le_bytes());
                done = true;
            }
            at = e + 46 + name_len;
        }
        assert!(done, "no member ending in {ext}");
        std::fs::write(zip_path, z).unwrap();
    }

    /// The `zip` crate's own reader, which this module uses, stops a member
    /// that inflates past the size the archive declares, so a damaged or
    /// hostile TIGER/Line file cannot fill memory or the disk. This test
    /// holds that behavior in place across `zip` upgrades.
    #[test]
    fn members_larger_than_declared_are_refused() {
        let dir = crate::session::tests::temp_dir("tiger-declared");
        // Block attributes: the table holds more bytes than the archive says.
        let z = synthetic_block_zip(&dir);
        assert!(read_tiger_block_zip(&z, &|_| true).is_ok());
        declare_size(&z, ".dbf", |s| s - 100);
        let e = read_tiger_block_zip(&z, &|_| true).unwrap_err().to_string();
        assert!(e.contains("larger than its declared"), "{e}");
        // Polygons: the same for the attribute table and for the shapes.
        let bg = synthetic_bg_zip(&dir.join("bg"));
        assert!(read_tiger_zip(&bg, &|_| true).is_ok());
        declare_size(&bg, ".shp", |s| s - 100);
        let e = read_tiger_zip(&bg, &|_| true).unwrap_err().to_string();
        assert!(e.contains("larger than its declared"), "{e}");
        let bg2 = synthetic_bg_zip(&dir.join("bg2"));
        declare_size(&bg2, ".dbf", |s| s - 100);
        let e = read_tiger_zip(&bg2, &|_| true).unwrap_err().to_string();
        assert!(e.contains("larger than its declared"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reads_and_filters_synthetic_shapefile() {
        let dir = crate::session::tests::temp_dir("tiger");
        let z = synthetic_bg_zip(&dir);
        let (prj, feats) = read_tiger_zip(&z, &|g: &str| g.starts_with("50007")).unwrap();
        assert!(prj.contains("North_American_1983"));
        assert_eq!(feats.len(), 2);
        assert_eq!(feats[0].geoid, "500070001001");
        // A 12-digit area survives exactly.
        assert_eq!(feats[0].land_area_m2, 123_456_789_012);
        assert_eq!(feats[1].water_area_m2, 15);
        assert_eq!(
            feats[0].internal_point,
            LonLat {
                lon: -73.2,
                lat: 44.5
            }
        );
        assert_eq!(feats[0].rings.len(), 1);
        assert!(feats[0].rings[0].exterior);
        assert_eq!(feats[0].rings[0].points.len(), 5);
        assert!(
            feats[0].rings[0]
                .points
                .iter()
                .all(|p| p.lon < -73.0 && p.lat > 44.0)
        );
        assert_eq!(
            feats[0].attribute("COUNTYFP"),
            Some(&AttrValue::Text("007".into()))
        );
        let order: Vec<&str> = feats[0]
            .attributes
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(order[..3], ["STATEFP", "COUNTYFP", "GEOID"]);
        // The temporary .shp was removed.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".part"))
            .collect();
        assert!(leftovers.is_empty());
        let (_, none) = read_tiger_zip(&z, &|_| false).unwrap();
        assert!(none.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}

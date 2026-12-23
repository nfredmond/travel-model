//! Export matched road segments for a single observation role. Stream the
//! verified map one link at a time, retaining only requested line geometry.

use super::{Direction, Report, Role, Row, usage};
use crate::{Result, RunError};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use tm_data::sha256::Sha256;

#[derive(Deserialize)]
struct Feature {
    #[serde(rename = "type")]
    kind: String,
    geometry: Line,
    properties: Properties,
}

#[derive(Deserialize)]
struct Properties {
    link_id: i64,
    a_node: Option<i64>,
    b_node: Option<i64>,
    osm_way_ids: Option<Vec<i64>>,
}

#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type")]
    kind: String,
    coordinates: Vec<[f64; 2]>,
}

type Selection<'a> = BTreeMap<i64, (&'a Row, Option<Line>)>;
struct Links<'a, 'b>(&'a mut Selection<'b>);

impl<'de> DeserializeSeed<'de> for Links<'_, '_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Links<'_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of road features")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
        while let Some(feature) = seq.next_element::<Feature>()? {
            let p = feature.properties;
            let Some((row, slot)) = self.0.get_mut(&p.link_id) else {
                continue;
            };
            let line = feature.geometry;
            let site = &row.count;
            if slot.is_some()
                || feature.kind != "Feature"
                || line.kind != "LineString"
                || line.coordinates.len() < 2
                || line
                    .coordinates
                    .iter()
                    .any(|&[x, y]| !(-180.0..=180.0).contains(&x) || !(-90.0..=90.0).contains(&y))
                || p.a_node.is_some_and(|id| id != site.a_node)
                || p.b_node.is_some_and(|id| id != site.b_node)
                || p.osm_way_ids
                    .is_some_and(|ids| !ids.contains(&site.osm_way_id))
            {
                return Err(de::Error::custom(format!(
                    "Invalid, duplicate or inconsistent road geometry for link {}",
                    p.link_id
                )));
            }
            *slot = Some(line);
        }
        Ok(())
    }
}

struct Collection<'a, 'b>(&'a mut Selection<'b>);

impl<'de> Visitor<'de> for Collection<'_, '_> {
    type Value = (String, String);
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the study's road FeatureCollection")
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let (mut kind, mut attribution, mut license) =
            (String::new(), String::new(), String::new());
        let mut loaded = false;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "features" if !loaded => {
                    map.next_value_seed(Links(self.0))?;
                    loaded = true;
                }
                "features" => return Err(de::Error::duplicate_field("features")),
                "type" => kind = map.next_value()?,
                "attribution" => attribution = map.next_value()?,
                "license" => license = map.next_value()?,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        if kind != "FeatureCollection"
            || !loaded
            || attribution.trim().is_empty()
            || license.trim().is_empty()
        {
            return Err(de::Error::custom(
                "Expected road features, attribution and license",
            ));
        }
        Ok((attribution, license))
    }
}

struct MapReader(File, Sha256);

impl Read for MapReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buffer)?;
        self.1.update(&buffer[..n]);
        Ok(n)
    }
}

/// Use the report just produced by compare(). The geometry represents a
/// model link, not the location of the counter. BA is reversed for arrows.
pub fn geojson(root: &Path, report: &Report, role: Role) -> Result<Value> {
    let rows = || report.rows.iter().filter(|r| r.count.role == role);
    let mut selected: Selection<'_> = rows()
        .filter(|r| r.modeled.is_some())
        .map(|r| (r.count.link_id, (r, None)))
        .collect();
    if selected.is_empty() {
        return Err(usage(
            "No matched observations for this role. Check the excluded sites.",
        ));
    }
    let path = root.join("results/link_volumes.geojson");
    let file = File::open(&path).map_err(|e| RunError::io(&path, e))?;
    let mut input = MapReader(file, Sha256::new());
    let mut parser = serde_json::Deserializer::from_reader(BufReader::new(&mut input));
    let (attribution, license) = (&mut parser)
        .deserialize_map(Collection(&mut selected))
        .map_err(|e| RunError::io(&path, e))?;
    parser.end().map_err(|e| RunError::io(&path, e))?;
    if input.1.finalize_hex() != report.road_map_sha256 {
        return Err(usage(
            "The road map changed. Reopen the original study before exporting.",
        ));
    }
    let mut features = Vec::new();
    for row in rows().filter(|r| r.modeled.is_some()) {
        let id = row.count.link_id;
        let line = selected[&id]
            .1
            .as_ref()
            .ok_or_else(|| usage(format!("Missing geometry for link {id}.")))?;
        let mut coords = line.coordinates.clone();
        let site = &row.count;
        if site.direction == Direction::BA {
            coords.reverse();
        }
        let mut props = json!(row);
        // "group" is a reserved field name in some GIS databases.
        props["sampling_group"] = json!(site.group);
        for key in ["excluded", "shared_boundary_ways", "group"] {
            props.as_object_mut().unwrap().remove(key);
        }
        props["shares_boundary_way"] = json!(!row.shared_boundary_ways.is_empty());
        props["units"] = json!("vehicles per weekday");
        props["road_source"] = json!(attribution);
        props["road_edits_up_to"] = json!(report.road_edits_up_to);
        props["model_status"] = json!(report.model_status);
        props["model_build"] = json!(report.model_build);
        props["seed"] = json!(report.seed);
        props["adjusted"] = json!(report.adjusted);
        props["converged"] = json!(report.convergence.converged);
        props["results_sha256"] = json!(report.results_sha256);
        props["csv_sha256"] = json!(report.csv_sha256);
        props["absolute_error"] = json!(row.difference.map(f64::abs));
        features.push(json!({
            "type":"Feature",
            "properties":props,
            "geometry":{"type":"LineString","coordinates":coords}
        }));
    }
    Ok(json!({
        "type":"FeatureCollection", "schema":"travel-model.weekday-links.v1",
        "role":role, "region":report.region, "submitted":rows().count(), "matched":features.len(),
        "comparison_build":report.comparison_build, "original_manifest_sha256":report.original_manifest_sha256,
        "network_sha256":report.network_sha256, "road_map_sha256":report.road_map_sha256,
        "attribution":attribution, "road_license":license,
        "about":"WGS 84 longitude, latitude. Matched model links, not counter locations. AB and BA lines follow travel direction. Total lines use A to B and represent both directions. Difference is modeled minus observed. See the JSON report for exclusions. Check rights for local counts before sharing.",
        "features":features
    }))
}

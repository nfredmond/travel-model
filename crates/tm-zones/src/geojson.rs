//! GeoJSON export of zone polygons and centroids for the app's map.
//!
//! Output follows RFC 7946: exterior rings counterclockwise, holes
//! clockwise, coordinates as longitude then latitude. TIGER/Line coordinates
//! are NAD83, not WGS84; in the contiguous United States the two differ by
//! about a meter, far below the default simplification tolerance, so they
//! are written as published and the difference is stated in the file.
//!
//! Numbers are formatted with a fixed number of decimals, so the same zones
//! give the same bytes on every machine.

use std::fmt::Write as _;

use tm_data::region::LonLat;

use crate::geom::{Polygon, ring_signed_area2};
use crate::simplify::{point_count, simplify_zones};
use crate::zones::ZoneSystem;

/// How to write zone geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoJsonOptions {
    /// Douglas-Peucker tolerance in meters; `None` writes boundaries as
    /// published. Shared edges between zones stay matched.
    pub simplify_tolerance_m: Option<f64>,
    /// Decimal places for coordinates (6 places is about 0.1 m).
    pub decimals: usize,
}

impl Default for GeoJsonOptions {
    /// 10 m simplification and 6 decimals: enough detail for a county map.
    fn default() -> Self {
        Self {
            simplify_tolerance_m: Some(10.0),
            decimals: 6,
        }
    }
}

/// What an export contains, for the app to report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeoJsonSummary {
    pub features: usize,
    pub points_published: usize,
    pub points_written: usize,
    pub bytes: usize,
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).expect("strings serialize")
}

fn push_ring(out: &mut String, ring: &[LonLat], ccw: bool, decimals: usize) -> usize {
    // Round first, then drop repeated points, then orient.
    let mut pts: Vec<(String, String)> = Vec::with_capacity(ring.len());
    for p in ring {
        let q = (
            format!("{:.*}", decimals, p.lon),
            format!("{:.*}", decimals, p.lat),
        );
        if pts.last() != Some(&q) {
            pts.push(q);
        }
    }
    let area = ring_signed_area2(ring);
    let reverse = (area > 0.0) != ccw && area != 0.0;
    if reverse {
        pts.reverse();
    }
    out.push('[');
    for (i, (x, y)) in pts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "[{x},{y}]");
    }
    out.push(']');
    pts.len()
}

/// Zone polygons as a GeoJSON FeatureCollection, one Feature per zone with
/// `zone_id`, `geoid`, `county_geoid`, `tract_geoid`, `land_acres`, the
/// centroid, and `urban_population_share` (the share of 2020 population in
/// Census urban blocks). Returns the text and a summary.
pub fn zones_geojson(zs: &ZoneSystem, opts: &GeoJsonOptions) -> (String, GeoJsonSummary) {
    let published: Vec<Vec<Polygon>> = zs.zones.iter().map(|z| z.polygons.clone()).collect();
    let polys = match opts.simplify_tolerance_m {
        Some(t) if t > 0.0 => simplify_zones(&published, t, &zs.projection()),
        _ => published.clone(),
    };
    let mut out = String::new();
    out.push_str("{\"type\":\"FeatureCollection\",");
    let _ = write!(
        out,
        "\"name\":{},\"attribution\":{},\"coordinates_note\":{},\"simplification_m\":{},",
        json_str(&format!("Zones, {}", zs.region_name)),
        json_str(&format!(
            "U.S. Census Bureau, {} TIGER/Line Shapefiles, block groups",
            zs.boundary_year
        )),
        json_str(
            "NAD83 longitude and latitude as published in TIGER/Line, written without datum conversion \
             (NAD83 and WGS84 differ by about 1 m in the contiguous United States)."
        ),
        opts.simplify_tolerance_m
            .filter(|t| *t > 0.0)
            .map(|t| format!("{t}"))
            .unwrap_or_else(|| "null".into())
    );
    out.push_str("\"features\":[");
    let mut written = 0usize;
    for (i, (z, zp)) in zs.zones.iter().zip(&polys).enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"type\":\"Feature\",\"id\":{},\"properties\":{{\"zone_id\":{},\"geoid\":{},\"tract_geoid\":{},\"county_geoid\":{},\"land_acres\":{:.2},\"centroid_lon\":{:.*},\"centroid_lat\":{:.*},\"urban_population_share\":{:.4}}},\"geometry\":{{\"type\":\"MultiPolygon\",\"coordinates\":[",
            z.zone_id,
            z.zone_id,
            json_str(&z.geoid),
            json_str(z.tract_geoid()),
            json_str(z.county_geoid()),
            z.land_acres(),
            opts.decimals,
            z.centroid.lon,
            opts.decimals,
            z.centroid.lat,
            z.urban_population_share()
        );
        for (pi, p) in zp.iter().enumerate() {
            if pi > 0 {
                out.push(',');
            }
            out.push('[');
            written += push_ring(&mut out, &p.exterior, true, opts.decimals);
            for h in &p.holes {
                out.push(',');
                written += push_ring(&mut out, h, false, opts.decimals);
            }
            out.push(']');
        }
        out.push_str("]}}");
    }
    out.push_str("]}\n");
    let summary = GeoJsonSummary {
        features: zs.zones.len(),
        points_published: point_count(&published),
        points_written: written,
        bytes: out.len(),
    };
    (out, summary)
}

/// Zone centroids as a GeoJSON FeatureCollection of points, with the method
/// that placed each.
pub fn centroids_geojson(zs: &ZoneSystem, decimals: usize) -> String {
    let mut out = String::from("{\"type\":\"FeatureCollection\",");
    let _ = write!(
        out,
        "\"name\":{},\"features\":[",
        json_str(&format!("Zone centroids, {}", zs.region_name))
    );
    for (i, z) in zs.zones.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let method = serde_json::to_string(&z.centroid_method).expect("enum serializes");
        let _ = write!(
            out,
            "{{\"type\":\"Feature\",\"id\":{},\"properties\":{{\"zone_id\":{},\"geoid\":{},\"centroid_method\":{},\"moved_inside\":{}}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[{:.*},{:.*}]}}}}",
            z.zone_id,
            z.zone_id,
            json_str(&z.geoid),
            method,
            z.centroid_moved_inside,
            decimals,
            z.centroid.lon,
            decimals,
            z.centroid.lat
        );
    }
    out.push_str("]}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zones::build_zone_system;
    use crate::zones::tests::{fixture, region};

    #[test]
    fn writes_valid_rfc7946_geojson() {
        let (bgs, blocks, jobs) = fixture();
        let zs = build_zone_system(&region(), &bgs, &blocks, Some(&jobs)).unwrap();
        let (text, summary) = zones_geojson(
            &zs,
            &GeoJsonOptions {
                simplify_tolerance_m: None,
                decimals: 6,
            },
        );
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["type"], "FeatureCollection");
        let feats = v["features"].as_array().unwrap();
        assert_eq!(feats.len(), 4);
        assert_eq!(summary.features, 4);
        assert_eq!(summary.bytes, text.len());
        let f = &feats[0];
        assert_eq!(f["properties"]["zone_id"], 1);
        assert_eq!(f["properties"]["geoid"], "500070001001");
        assert_eq!(f["properties"]["county_geoid"], "50007");
        // The fixture's blocks are all urban.
        assert_eq!(f["properties"]["urban_population_share"], 1.0);
        assert_eq!(f["geometry"]["type"], "MultiPolygon");
        // The fixture's rings are clockwise; the export is counterclockwise.
        let ring: Vec<LonLat> = f["geometry"]["coordinates"][0][0]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| LonLat {
                lon: c[0].as_f64().unwrap(),
                lat: c[1].as_f64().unwrap(),
            })
            .collect();
        assert!(ring_signed_area2(&ring) > 0.0);
        assert_eq!(ring.first(), ring.last());
        assert_eq!(ring.len(), 5);
        // Repeatable to the byte.
        let (again, _) = zones_geojson(
            &zs,
            &GeoJsonOptions {
                simplify_tolerance_m: None,
                decimals: 6,
            },
        );
        assert_eq!(again, text);
        // Centroids.
        let c: serde_json::Value = serde_json::from_str(&centroids_geojson(&zs, 6)).unwrap();
        assert_eq!(
            c["features"][2]["properties"]["centroid_method"],
            "housing_units"
        );
        assert_eq!(c["features"][2]["geometry"]["coordinates"][0], -72.978);
    }
}

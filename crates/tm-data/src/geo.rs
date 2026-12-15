//! Geometry for selecting source data by region: great-circle lengths, a
//! buffered point-in-region test, and clipping a line to the region.
//!
//! Coordinates are longitude and latitude in decimal degrees. County polygons
//! come from TIGER/Line (NAD83) and OpenStreetMap and GTFS use WGS84; in the
//! contiguous United States the two datums differ by about a meter, which this
//! module ignores. Regions that cross the 180th meridian are refused.
//!
//! Distances for the buffer are measured in a local tangent plane centred on
//! the point being tested, which is accurate to well under 0.1 percent at the
//! few-kilometer distances a buffer uses. Lengths use the haversine formula on
//! a sphere of radius [`EARTH_RADIUS_M`].

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};
use crate::region::LonLat;
use crate::tiger::Boundaries;

/// Mean Earth radius in meters (IUGG value, R1).
pub const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// Meters per degree of arc on that sphere.
const M_PER_DEG: f64 = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;

/// Great-circle distance in meters between two points (haversine formula).
pub fn haversine_m(a: LonLat, b: LonLat) -> f64 {
    let (p1, p2) = (a.lat.to_radians(), b.lat.to_radians());
    let dp = p2 - p1;
    let dl = (b.lon - a.lon).to_radians();
    let h =
        libm::sin(dp / 2.0).powi(2) + libm::cos(p1) * libm::cos(p2) * libm::sin(dl / 2.0).powi(2);
    2.0 * EARTH_RADIUS_M * libm::asin(h.sqrt().min(1.0))
}

/// Great-circle length in meters of a polyline, summed segment by segment in
/// order.
pub fn polyline_length_m(points: &[LonLat]) -> f64 {
    points.windows(2).map(|w| haversine_m(w[0], w[1])).sum()
}

/// A longitude and latitude box.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
}

impl BBox {
    fn empty() -> Self {
        Self {
            min_lon: f64::INFINITY,
            min_lat: f64::INFINITY,
            max_lon: f64::NEG_INFINITY,
            max_lat: f64::NEG_INFINITY,
        }
    }
    fn add(&mut self, p: LonLat) {
        self.min_lon = self.min_lon.min(p.lon);
        self.min_lat = self.min_lat.min(p.lat);
        self.max_lon = self.max_lon.max(p.lon);
        self.max_lat = self.max_lat.max(p.lat);
    }
    pub fn contains(&self, p: LonLat) -> bool {
        p.lon >= self.min_lon
            && p.lon <= self.max_lon
            && p.lat >= self.min_lat
            && p.lat <= self.max_lat
    }
    /// True when the boxes share any point (edges included).
    pub fn intersects(&self, o: &BBox) -> bool {
        self.min_lon <= o.max_lon
            && o.min_lon <= self.max_lon
            && self.min_lat <= o.max_lat
            && o.min_lat <= self.max_lat
    }
    /// The box grown by `m` meters on every side (conservative in longitude).
    pub fn expanded_m(&self, m: f64) -> BBox {
        let dlat = m / M_PER_DEG * 1.001;
        let lat = self.min_lat.abs().max(self.max_lat.abs()) + dlat;
        let dlon = m / (M_PER_DEG * libm::cos(lat.min(89.0).to_radians())) * 1.001;
        BBox {
            min_lon: self.min_lon - dlon,
            min_lat: self.min_lat - dlat,
            max_lon: self.max_lon + dlon,
            max_lat: self.max_lat + dlat,
        }
    }
}

/// Distance in meters from `p` to segment `a`-`b`, in a tangent plane at `p`.
fn point_segment_m(p: LonLat, a: LonLat, b: LonLat) -> f64 {
    let k = libm::cos(p.lat.to_radians()) * M_PER_DEG;
    let (ax, ay) = ((a.lon - p.lon) * k, (a.lat - p.lat) * M_PER_DEG);
    let (bx, by) = ((b.lon - p.lon) * k, (b.lat - p.lat) * M_PER_DEG);
    let (dx, dy) = (bx - ax, by - ay);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (-(ax * dx + ay * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (ax + t * dx, ay + t * dy);
    (x * x + y * y).sqrt()
}

/// Parameter `t` in (0, 1) where segment `p`-`q` crosses segment `a`-`b`,
/// computed in the longitude-latitude plane.
fn crossing(p: LonLat, q: LonLat, a: LonLat, b: LonLat) -> Option<f64> {
    let (rx, ry) = (q.lon - p.lon, q.lat - p.lat);
    let (sx, sy) = (b.lon - a.lon, b.lat - a.lat);
    let den = rx * sy - ry * sx;
    if den == 0.0 {
        return None;
    }
    let (wx, wy) = (a.lon - p.lon, a.lat - p.lat);
    let t = (wx * sy - wy * sx) / den;
    let u = (wx * ry - wy * rx) / den;
    (t > 0.0 && t < 1.0 && (0.0..=1.0).contains(&u)).then_some(t)
}

/// A region (a set of polygon rings) grown by a buffer, with indexes for fast
/// tests. A point is in the buffered region when it is inside a polygon or
/// within the buffer distance of a polygon edge. Rings are combined with the
/// even-odd rule, which treats holes correctly for non-overlapping counties.
#[derive(Clone, Debug)]
pub struct RegionShape {
    buffer_m: f64,
    edges: Vec<(LonLat, LonLat)>,
    bbox: BBox,
    outer: BBox,
    // Latitude bands for ray casting.
    row_lat0: f64,
    row_h: f64,
    rows: Vec<Vec<u32>>,
    // Grid over `outer`: edges whose buffered box touches each cell.
    nx: usize,
    ny: usize,
    cell_w: f64,
    cell_h: f64,
    cells: Vec<Vec<u32>>,
    /// For cells with no edge nearby: whether the whole cell is inside.
    cell_inside: Vec<bool>,
}

impl RegionShape {
    /// Builds the shape from rings (each a closed or open list of points) and
    /// a buffer in meters (0 for the polygons alone).
    pub fn new(rings: &[Vec<LonLat>], buffer_m: f64) -> Result<Self> {
        if !(buffer_m >= 0.0 && buffer_m.is_finite()) {
            return Err(DataError::Invalid(format!(
                "the buffer must be zero or more meters, not {buffer_m}"
            )));
        }
        let mut edges = Vec::new();
        let mut bbox = BBox::empty();
        for ring in rings {
            if ring.len() < 3 {
                continue;
            }
            let mut rb = BBox::empty();
            for p in ring {
                if !(p.lon.is_finite() && p.lat.is_finite()) {
                    return Err(DataError::Invalid(
                        "a boundary has a non-numeric coordinate".into(),
                    ));
                }
                rb.add(*p);
                bbox.add(*p);
            }
            if rb.max_lon - rb.min_lon > 180.0 {
                return Err(DataError::Invalid(
                    "a boundary crosses the 180th meridian, which is not supported yet".into(),
                ));
            }
            for w in ring.windows(2) {
                if w[0] != w[1] {
                    edges.push((w[0], w[1]));
                }
            }
            let (first, last) = (ring[0], ring[ring.len() - 1]);
            if first != last {
                edges.push((last, first));
            }
        }
        if edges.is_empty() {
            return Err(DataError::Invalid(
                "the region has no polygon to test against".into(),
            ));
        }
        let outer = bbox.expanded_m(buffer_m);

        // Rows for ray casting: about 4 edges per row on average.
        let n_rows = (edges.len() / 4).clamp(1, 4096);
        let row_h = ((bbox.max_lat - bbox.min_lat) / n_rows as f64).max(1e-9);
        let mut rows = vec![Vec::new(); n_rows];
        for (i, (a, b)) in edges.iter().enumerate() {
            let lo = ((a.lat.min(b.lat) - bbox.min_lat) / row_h).floor().max(0.0) as usize;
            let hi = ((a.lat.max(b.lat) - bbox.min_lat) / row_h).floor().max(0.0) as usize;
            for r in rows
                .iter_mut()
                .take(hi.min(n_rows - 1) + 1)
                .skip(lo.min(n_rows - 1))
            {
                r.push(i as u32);
            }
        }

        // Grid: cells about half the buffer wide, between 250 m and whatever
        // keeps the grid at most 512 cells on a side.
        let mid_lat = libm::cos(((outer.min_lat + outer.max_lat) / 2.0).to_radians());
        let width_m = (outer.max_lon - outer.min_lon) * M_PER_DEG * mid_lat;
        let height_m = (outer.max_lat - outer.min_lat) * M_PER_DEG;
        let target = (buffer_m / 2.0).max(250.0);
        let nx = ((width_m / target).ceil() as usize).clamp(1, 512);
        let ny = ((height_m / target).ceil() as usize).clamp(1, 512);
        let cell_w = (outer.max_lon - outer.min_lon) / nx as f64;
        let cell_h = (outer.max_lat - outer.min_lat) / ny as f64;
        let mut shape = Self {
            buffer_m,
            edges,
            bbox,
            outer,
            row_lat0: bbox.min_lat,
            row_h,
            rows,
            nx,
            ny,
            cell_w,
            cell_h,
            cells: vec![Vec::new(); nx * ny],
            cell_inside: vec![false; nx * ny],
        };
        for i in 0..shape.edges.len() {
            let (a, b) = shape.edges[i];
            let mut eb = BBox::empty();
            eb.add(a);
            eb.add(b);
            let eb = eb.expanded_m(buffer_m);
            let (x0, y0) = shape.cell_of(LonLat {
                lon: eb.min_lon,
                lat: eb.min_lat,
            });
            let (x1, y1) = shape.cell_of(LonLat {
                lon: eb.max_lon,
                lat: eb.max_lat,
            });
            for y in y0..=y1 {
                for x in x0..=x1 {
                    shape.cells[y * nx + x].push(i as u32);
                }
            }
        }
        for y in 0..ny {
            for x in 0..nx {
                let c = y * nx + x;
                if shape.cells[c].is_empty() {
                    let centre = LonLat {
                        lon: outer.min_lon + (x as f64 + 0.5) * cell_w,
                        lat: outer.min_lat + (y as f64 + 0.5) * cell_h,
                    };
                    shape.cell_inside[c] = shape.in_polygon(centre);
                }
            }
        }
        Ok(shape)
    }

    /// The region's county polygons, grown by `buffer_m`.
    pub fn from_boundaries(b: &Boundaries, buffer_m: f64) -> Result<Self> {
        let rings: Vec<Vec<LonLat>> = b
            .features
            .iter()
            .flat_map(|f| f.rings.iter().map(|r| r.points.clone()))
            .collect();
        Self::new(&rings, buffer_m)
    }

    pub fn buffer_m(&self) -> f64 {
        self.buffer_m
    }

    /// Box around the polygons, without the buffer.
    pub fn bbox(&self) -> BBox {
        self.bbox
    }

    /// Box around the buffered region.
    pub fn buffered_bbox(&self) -> BBox {
        self.outer
    }

    /// Every vertex of the polygons, in ring order.
    pub fn vertices(&self) -> impl Iterator<Item = LonLat> + '_ {
        self.edges.iter().map(|e| e.0)
    }

    fn cell_of(&self, p: LonLat) -> (usize, usize) {
        let x = ((p.lon - self.outer.min_lon) / self.cell_w).floor();
        let y = ((p.lat - self.outer.min_lat) / self.cell_h).floor();
        (
            (x.max(0.0) as usize).min(self.nx - 1),
            (y.max(0.0) as usize).min(self.ny - 1),
        )
    }

    /// True when the point is inside the polygons (no buffer), by ray casting
    /// toward increasing longitude.
    pub fn in_polygon(&self, p: LonLat) -> bool {
        if !self.bbox.contains(p) {
            return false;
        }
        let r = (((p.lat - self.row_lat0) / self.row_h).floor().max(0.0) as usize)
            .min(self.rows.len() - 1);
        let mut inside = false;
        for &i in &self.rows[r] {
            let (a, b) = self.edges[i as usize];
            if (a.lat > p.lat) != (b.lat > p.lat) {
                let x = a.lon + (p.lat - a.lat) / (b.lat - a.lat) * (b.lon - a.lon);
                if x > p.lon {
                    inside = !inside;
                }
            }
        }
        inside
    }

    /// True when the point is in the buffered region.
    pub fn contains(&self, p: LonLat) -> bool {
        if !self.outer.contains(p) {
            return false;
        }
        let (x, y) = self.cell_of(p);
        let c = y * self.nx + x;
        let list = &self.cells[c];
        if list.is_empty() {
            return self.cell_inside[c];
        }
        if self.buffer_m > 0.0 {
            for &i in list {
                let (a, b) = self.edges[i as usize];
                if point_segment_m(p, a, b) <= self.buffer_m {
                    return true;
                }
            }
        }
        self.in_polygon(p)
    }

    /// Great-circle length in meters of the parts of a polyline inside the
    /// polygons (the buffer is not used). Each segment is cut where it crosses
    /// a polygon edge and each piece is kept when its midpoint is inside.
    pub fn length_inside_m(&self, points: &[LonLat]) -> f64 {
        let mut total = 0.0;
        let mut cand: Vec<u32> = Vec::new();
        for w in points.windows(2) {
            let (p, q) = (w[0], w[1]);
            let mut sb = BBox::empty();
            sb.add(p);
            sb.add(q);
            if !sb.intersects(&self.bbox) {
                continue;
            }
            cand.clear();
            let (x0, y0) = self.cell_of(LonLat {
                lon: sb.min_lon,
                lat: sb.min_lat,
            });
            let (x1, y1) = self.cell_of(LonLat {
                lon: sb.max_lon,
                lat: sb.max_lat,
            });
            for y in y0..=y1 {
                for x in x0..=x1 {
                    cand.extend_from_slice(&self.cells[y * self.nx + x]);
                }
            }
            cand.sort_unstable();
            cand.dedup();
            let mut ts: Vec<f64> = vec![0.0, 1.0];
            for &i in &cand {
                let (a, b) = self.edges[i as usize];
                if let Some(t) = crossing(p, q, a, b) {
                    ts.push(t);
                }
            }
            ts.sort_by(f64::total_cmp);
            let at = |t: f64| LonLat {
                lon: p.lon + t * (q.lon - p.lon),
                lat: p.lat + t * (q.lat - p.lat),
            };
            for t in ts.windows(2) {
                if t[1] > t[0] && self.in_polygon(at((t[0] + t[1]) / 2.0)) {
                    total += haversine_m(at(t[0]), at(t[1]));
                }
            }
        }
        total
    }
}

/// Planar area of a polygon set in square meters, for ranking extracts by
/// size: each polygon is an exterior ring followed by holes, as in GeoJSON.
pub fn approx_area_m2(polygons: &[Vec<Vec<LonLat>>]) -> f64 {
    let ring_area = |r: &Vec<LonLat>| -> f64 {
        if r.len() < 3 {
            return 0.0;
        }
        let lat_c = r.iter().map(|p| p.lat).sum::<f64>() / r.len() as f64;
        let k = libm::cos(lat_c.to_radians());
        let mut s = 0.0;
        for i in 0..r.len() {
            let (a, b) = (r[i], r[(i + 1) % r.len()]);
            s += a.lon * b.lat - b.lon * a.lat;
        }
        (s / 2.0).abs() * k * M_PER_DEG * M_PER_DEG
    };
    polygons
        .iter()
        .map(|poly| {
            let mut it = poly.iter();
            let ext = it.next().map(ring_area).unwrap_or(0.0);
            ext - it.map(ring_area).sum::<f64>()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ll(lon: f64, lat: f64) -> LonLat {
        LonLat { lon, lat }
    }

    /// A 0.2 by 0.2 degree square near Burlington, Vermont, with a hole.
    fn square_with_hole() -> Vec<Vec<LonLat>> {
        vec![
            vec![
                ll(-73.2, 44.4),
                ll(-73.0, 44.4),
                ll(-73.0, 44.6),
                ll(-73.2, 44.6),
                ll(-73.2, 44.4),
            ],
            vec![
                ll(-73.12, 44.48),
                ll(-73.08, 44.48),
                ll(-73.08, 44.52),
                ll(-73.12, 44.52),
            ],
        ]
    }

    #[test]
    fn haversine_known_distance() {
        // One degree of latitude on this sphere: R * pi / 180.
        let d = haversine_m(ll(-73.0, 44.0), ll(-73.0, 45.0));
        assert!((d - 111_195.08).abs() < 0.05, "{d}");
        // A quarter of the equator.
        let q = haversine_m(ll(0.0, 0.0), ll(90.0, 0.0));
        assert!((q - EARTH_RADIUS_M * std::f64::consts::FRAC_PI_2).abs() < 1e-6);
        assert_eq!(polyline_length_m(&[ll(0.0, 0.0)]), 0.0);
    }

    #[test]
    fn polygon_holes_and_buffer() {
        let rings = square_with_hole();
        let s0 = RegionShape::new(&rings, 0.0).unwrap();
        assert!(s0.in_polygon(ll(-73.15, 44.45)));
        assert!(!s0.in_polygon(ll(-73.10, 44.50)), "inside the hole");
        assert!(!s0.contains(ll(-73.10, 44.50)));
        assert!(!s0.in_polygon(ll(-72.99, 44.5)));

        let s = RegionShape::new(&rings, 5_000.0).unwrap();
        // 0.05 degrees east of the east edge at 44.5 N is about 3.97 km: in.
        assert!(s.contains(ll(-72.95, 44.5)));
        // 0.07 degrees east is about 5.56 km: out.
        assert!(!s.contains(ll(-72.93, 44.5)));
        // North of the top edge: 0.04 degrees is 4.45 km (in), 0.05 is 5.56 km (out).
        assert!(s.contains(ll(-73.1, 44.64)));
        assert!(!s.contains(ll(-73.1, 44.65)));
        // Past a corner the buffer is round: 0.035 degrees both ways is
        // 2.78 km east and 3.89 km north, 4.78 km in all: in. 0.04 each is
        // 5.47 km: out.
        assert!(s.contains(ll(-72.965, 44.635)));
        assert!(!s.contains(ll(-72.96, 44.64)));
        // The hole is within 5 km of its own edges, so it is in the buffer.
        assert!(s.contains(ll(-73.10, 44.50)));
        // Far away.
        assert!(!s.contains(ll(-80.0, 40.0)));
        let bb = s.buffered_bbox();
        assert!(bb.min_lon < -73.26 && bb.max_lat > 44.64);
    }

    #[test]
    fn clipped_length() {
        let s = RegionShape::new(&square_with_hole(), 0.0).unwrap();
        // A line along 44.45 N from -73.3 to -72.9 is inside for 0.2 degrees.
        let line = [ll(-73.3, 44.45), ll(-72.9, 44.45)];
        let want = haversine_m(ll(-73.2, 44.45), ll(-73.0, 44.45));
        let got = s.length_inside_m(&line);
        assert!((got - want).abs() < 0.5, "{got} vs {want}");
        // Through the hole: the 0.04-degree hole is removed.
        let line = [ll(-73.3, 44.5), ll(-72.9, 44.5)];
        let hole = haversine_m(ll(-73.12, 44.5), ll(-73.08, 44.5));
        let got = s.length_inside_m(&line);
        let want = haversine_m(ll(-73.2, 44.5), ll(-73.0, 44.5)) - hole;
        assert!((got - want).abs() < 0.5, "{got} vs {want}");
        // Entirely outside.
        assert_eq!(s.length_inside_m(&[ll(-74.0, 44.0), ll(-74.1, 44.1)]), 0.0);
    }

    #[test]
    fn refuses_bad_input() {
        assert!(RegionShape::new(&[], 0.0).is_err());
        assert!(RegionShape::new(&square_with_hole(), -1.0).is_err());
        let wrap = vec![vec![
            ll(179.0, 51.0),
            ll(-179.0, 51.0),
            ll(-179.0, 52.0),
            ll(179.0, 52.0),
        ]];
        assert!(RegionShape::new(&wrap, 0.0).is_err());
    }

    #[test]
    fn area_ranks_sizes() {
        let small = vec![square_with_hole()];
        let big = vec![vec![vec![
            ll(-74.0, 44.0),
            ll(-72.0, 44.0),
            ll(-72.0, 46.0),
            ll(-74.0, 46.0),
        ]]];
        let a = approx_area_m2(&small);
        // About 15.9 km by 22.2 km, less the hole.
        assert!(a > 3.3e8 && a < 3.6e8, "{a}");
        assert!(approx_area_m2(&big) > 100.0 * a);
    }
}

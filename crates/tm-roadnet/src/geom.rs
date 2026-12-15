//! Geometry: great-circle lengths with the software math library (so a
//! length is the same bits on every operating system), points along a line,
//! and polygons for zones and area types.

use serde::{Deserialize, Serialize};
pub use tm_data::region::LonLat;

/// Mean Earth radius in meters (IUGG R1), the value `tm-data` uses.
pub const EARTH_RADIUS_M: f64 = 6_371_008.8;

const DEG: f64 = std::f64::consts::PI / 180.0;

/// Great-circle distance in meters (haversine formula), computed with
/// `libm` so the result does not depend on the platform math library.
pub fn haversine_m(a: LonLat, b: LonLat) -> f64 {
    let (p1, p2) = (a.lat * DEG, b.lat * DEG);
    let dp = p2 - p1;
    let dl = (b.lon - a.lon) * DEG;
    let s1 = libm::sin(dp / 2.0);
    let s2 = libm::sin(dl / 2.0);
    let h = s1 * s1 + libm::cos(p1) * libm::cos(p2) * s2 * s2;
    2.0 * EARTH_RADIUS_M * libm::asin(h.sqrt().min(1.0))
}

/// Length of a polyline in meters, summed segment by segment in order.
pub fn polyline_m(points: &[LonLat]) -> f64 {
    let mut s = 0.0;
    for w in points.windows(2) {
        s += haversine_m(w[0], w[1]);
    }
    s
}

/// The point halfway along a polyline by length.
pub fn midpoint(points: &[LonLat]) -> LonLat {
    match points.len() {
        0 => LonLat { lon: 0.0, lat: 0.0 },
        1 => points[0],
        _ => {
            let total = polyline_m(points);
            let half = total / 2.0;
            let mut run = 0.0;
            for w in points.windows(2) {
                let d = haversine_m(w[0], w[1]);
                if run + d >= half && d > 0.0 {
                    let t = (half - run) / d;
                    return LonLat {
                        lon: w[0].lon + t * (w[1].lon - w[0].lon),
                        lat: w[0].lat + t * (w[1].lat - w[0].lat),
                    };
                }
                run += d;
            }
            points[points.len() - 1]
        }
    }
}

/// Squared planar distance in a local equirectangular projection, in
/// square meters. Used only to rank nearby candidates, never as a length.
pub fn planar_d2(a: LonLat, b: LonLat) -> f64 {
    let k = libm::cos((a.lat + b.lat) / 2.0 * DEG);
    let dx = (b.lon - a.lon) * DEG * k * EARTH_RADIUS_M;
    let dy = (b.lat - a.lat) * DEG * EARTH_RADIUS_M;
    dx * dx + dy * dy
}

/// A polygon given as rings (exterior rings and holes together), tested with
/// the even-odd rule, as TIGER/Line and GeoJSON polygons are drawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Polygon {
    pub rings: Vec<Vec<LonLat>>,
    min_lon: f64,
    min_lat: f64,
    max_lon: f64,
    max_lat: f64,
}

impl Polygon {
    /// A polygon from rings. Rings with fewer than three points are ignored.
    pub fn new(rings: Vec<Vec<LonLat>>) -> Polygon {
        let rings: Vec<Vec<LonLat>> = rings.into_iter().filter(|r| r.len() >= 3).collect();
        let (mut a, mut b, mut c, mut d) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for p in rings.iter().flatten() {
            a = a.min(p.lon);
            b = b.min(p.lat);
            c = c.max(p.lon);
            d = d.max(p.lat);
        }
        Polygon {
            rings,
            min_lon: a,
            min_lat: b,
            max_lon: c,
            max_lat: d,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rings.is_empty()
    }

    /// True when the point is inside (even-odd ray casting toward increasing
    /// longitude). Points exactly on an edge may fall either way.
    pub fn contains(&self, p: LonLat) -> bool {
        if p.lon < self.min_lon
            || p.lon > self.max_lon
            || p.lat < self.min_lat
            || p.lat > self.max_lat
        {
            return false;
        }
        let mut inside = false;
        for ring in &self.rings {
            let n = ring.len();
            for i in 0..n {
                let (a, b) = (ring[i], ring[(i + 1) % n]);
                if (a.lat > p.lat) != (b.lat > p.lat) {
                    let x = a.lon + (p.lat - a.lat) / (b.lat - a.lat) * (b.lon - a.lon);
                    if x > p.lon {
                        inside = !inside;
                    }
                }
            }
        }
        inside
    }

    /// Squared distance in meters from a point to the polygon's bounding
    /// box, zero inside the box, in a local equirectangular projection at
    /// the point. Never more than [`Self::distance_m2`].
    pub fn bbox_distance_m2(&self, p: LonLat) -> f64 {
        if self.rings.is_empty() {
            return f64::INFINITY;
        }
        let gap = |v: f64, lo: f64, hi: f64| {
            if v < lo {
                lo - v
            } else if v > hi {
                v - hi
            } else {
                0.0
            }
        };
        let k = libm::cos(p.lat * DEG);
        let dx = gap(p.lon, self.min_lon, self.max_lon) * DEG * k * EARTH_RADIUS_M;
        let dy = gap(p.lat, self.min_lat, self.max_lat) * DEG * EARTH_RADIUS_M;
        dx * dx + dy * dy
    }

    /// Squared distance in meters from a point to the nearest edge of the
    /// polygon, in a local equirectangular projection at the point. Used to
    /// find the nearest zone to a point that lies in none.
    pub fn distance_m2(&self, p: LonLat) -> f64 {
        let k = libm::cos(p.lat * DEG) * DEG * EARTH_RADIUS_M;
        let m = DEG * EARTH_RADIUS_M;
        let mut best = f64::INFINITY;
        for ring in &self.rings {
            let n = ring.len();
            for i in 0..n {
                let (a, b) = (ring[i], ring[(i + 1) % n]);
                let (ax, ay) = ((a.lon - p.lon) * k, (a.lat - p.lat) * m);
                let (bx, by) = ((b.lon - p.lon) * k, (b.lat - p.lat) * m);
                let (ex, ey) = (bx - ax, by - ay);
                let len2 = ex * ex + ey * ey;
                let t = if len2 > 0.0 {
                    (-(ax * ex + ay * ey) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let (cx, cy) = (ax + t * ex, ay + t * ey);
                best = best.min(cx * cx + cy * cy);
            }
        }
        best
    }

    /// Area in square meters, by the shoelace formula in a local
    /// equirectangular projection (accurate to well under 1 percent for a
    /// zone-sized polygon). Signed ring areas are summed, so a hole drawn in
    /// the opposite direction to its outer ring subtracts, as TIGER/Line
    /// draws them.
    pub fn area_m2(&self) -> f64 {
        let mut total = 0.0;
        for ring in &self.rings {
            let lat0 = ring.iter().map(|p| p.lat).sum::<f64>() / ring.len() as f64;
            let k = libm::cos(lat0 * DEG);
            let n = ring.len();
            let mut s = 0.0;
            for i in 0..n {
                let (a, b) = (ring[i], ring[(i + 1) % n]);
                s += a.lon * b.lat - b.lon * a.lat;
            }
            total += s / 2.0 * k * (DEG * EARTH_RADIUS_M) * (DEG * EARTH_RADIUS_M);
        }
        total.abs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(lon: f64, lat: f64) -> LonLat {
        LonLat { lon, lat }
    }

    #[test]
    fn one_degree_of_latitude() {
        // 1 degree of arc on a 6,371,008.8 m sphere is 111,195.08 m.
        let d = haversine_m(p(-73.0, 44.0), p(-73.0, 45.0));
        assert!((d - 111_195.08).abs() < 0.01, "{d}");
    }

    #[test]
    fn matches_tm_data_haversine() {
        let a = p(-73.2121, 44.4762);
        let b = p(-73.1115, 44.4906);
        let ours = haversine_m(a, b);
        let theirs = tm_data::geo::haversine_m(a, b);
        assert!((ours - theirs).abs() < 1e-6);
    }

    #[test]
    fn midpoint_of_a_bent_line() {
        let line = [p(0.0, 0.0), p(0.0, 1.0), p(1.0, 1.0)];
        let m = midpoint(&line);
        assert!((m.lat - 1.0).abs() < 1e-3 && m.lon.abs() < 1e-3, "{m:?}");
    }

    #[test]
    fn polygon_with_hole() {
        let outer = vec![p(0.0, 0.0), p(4.0, 0.0), p(4.0, 4.0), p(0.0, 4.0)];
        let hole = vec![p(1.0, 1.0), p(3.0, 1.0), p(3.0, 3.0), p(1.0, 3.0)];
        let poly = Polygon::new(vec![outer, hole]);
        assert!(poly.contains(p(0.5, 0.5)));
        assert!(!poly.contains(p(2.0, 2.0)));
        assert!(!poly.contains(p(5.0, 2.0)));
    }

    #[test]
    fn distance_to_a_square() {
        let s = 0.01;
        let poly = Polygon::new(vec![vec![p(0.0, 0.0), p(s, 0.0), p(s, s), p(0.0, s)]]);
        let m = DEG * EARTH_RADIUS_M;
        // 0.005 degree of latitude north of the top edge, above its middle.
        let d = poly.distance_m2(p(0.005, 0.015)).sqrt();
        assert!((d - 0.005 * m).abs() < 0.01, "{d}");
        assert!(poly.bbox_distance_m2(p(0.005, 0.015)) <= poly.distance_m2(p(0.005, 0.015)) + 1e-6);
        // Off the corner: straight-line distance to the corner.
        let q = p(0.02, 0.02);
        let k = libm::cos(0.02 * DEG);
        let want = ((0.01 * m * k).powi(2) + (0.01 * m).powi(2)).sqrt();
        assert!((poly.distance_m2(q).sqrt() - want).abs() < 0.01);
        assert_eq!(poly.bbox_distance_m2(p(0.005, 0.005)), 0.0);
    }

    #[test]
    fn square_area() {
        let s = 0.01;
        let poly = Polygon::new(vec![vec![p(0.0, 0.0), p(s, 0.0), p(s, s), p(0.0, s)]]);
        let side = s * DEG * EARTH_RADIUS_M;
        assert!((poly.area_m2() / (side * side) - 1.0).abs() < 1e-4);
    }
}

//! Geometry the transit graph builder relies on, written to follow the
//! libraries upstream calls, step by step:
//!
//! * EPSG:4326 to EPSG:3857 and back, as PROJ 9 runs the pipeline pyproj
//!   builds (`unitconvert` degrees to radians, then spherical `webmerc` with
//!   a = 6378137 m): x = a * lon * (pi/180), y = a * asinh(tan(lat * pi/180)),
//!   and back lat = atan(sinh(y / a)) * (180/pi).
//! * The polygon centroid of GEOS (Shapely's `centroid`), which follows the
//!   JTS `Centroid` method: triangles fanned from each shell's first vertex,
//!   signed by ring orientation, areas and centroids summed in ring order.
//!   Written here from the method; GEOS itself is LGPL and was not copied.
//! * AequilibraE's `haversine` (`utils/geo_utils.py:7-21`) in NumPy's order of
//!   operations, Earth radius 6,367,000 m.
//! * The nearest-neighbor and fixed-radius queries upstream runs with
//!   SciPy's `KDTree`, done here by brute force with the same distance
//!   formula, sqrt(dx*dx + dy*dy).
//!
//! `tm_core::math` supplies `sin`, `cos`, and `sqrt`. It has no `tan`,
//! `asinh`, `atan`, `sinh`, or `asin`; those come from the same `libm`
//! crate it wraps, so results are the same on every platform. They can
//! still differ from the platform library PROJ and NumPy call in the last
//! bit, which is why the coordinate and walk-time criteria are not exact.

use std::f64::consts::PI;

/// WGS 84 semi-major axis, the sphere radius `webmerc` uses.
pub const WEBMERC_A: f64 = 6378137.0;
/// PROJ's `deg` conversion factor (`unitconvert`, angular units table).
const DEG: f64 = 0.017453292519943296;
/// Earth radius in `aequilibrae.utils.geo_utils.haversine`.
pub const HAVERSINE_RADIUS_M: f64 = 6367000.0;

/// A point in projected meters (EPSG:3857).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xy {
    pub x: f64,
    pub y: f64,
}

/// EPSG:4326 (longitude, latitude in degrees) to EPSG:3857.
pub fn to_web_mercator(lon: f64, lat: f64) -> Xy {
    let lam = lon * DEG;
    let phi = lat * DEG;
    Xy {
        x: WEBMERC_A * lam,
        y: WEBMERC_A * libm::asinh(libm::tan(phi)),
    }
}

/// EPSG:3857 to EPSG:4326 (longitude, latitude in degrees).
pub fn from_web_mercator(p: Xy) -> (f64, f64) {
    let ra = 1.0 / WEBMERC_A;
    let x = p.x * ra;
    let y = p.y * ra;
    let phi = libm::atan(libm::sinh(y));
    let to_deg = 1.0 / DEG;
    (x * to_deg, phi * to_deg)
}

/// A polygon: its shell, then its holes; each ring closed (last point equals
/// the first), as Shapely stores them.
pub type Polygon = Vec<Vec<Xy>>;

/// Orientation of `q` against the segment `p1` to `p2`: 1 counterclockwise,
/// -1 clockwise, 0 collinear.
fn orientation_index(p1: Xy, p2: Xy, q: Xy) -> i32 {
    let det = (p2.x - p1.x) * (q.y - p1.y) - (p2.y - p1.y) * (q.x - p1.x);
    if det > 0.0 {
        1
    } else if det < 0.0 {
        -1
    } else {
        0
    }
}

/// Whether a closed ring runs counterclockwise, by the JTS
/// `Orientation.isCCW` method: the orientation of the cap at the ring's
/// highest point, or the direction of a flat top. Flat or degenerate rings
/// count as not counterclockwise.
pub fn is_ccw(ring: &[Xy]) -> bool {
    if ring.len() < 4 {
        return false;
    }
    let n = ring.len() - 1; // points without the closing one
    let mut up_hi = 0usize;
    let mut up_low: Option<usize> = None;
    let mut prev_y = ring[0].y;
    for (i, p) in ring.iter().enumerate().take(n + 1).skip(1) {
        if p.y > prev_y && p.y >= ring[up_hi].y {
            up_hi = i;
            up_low = Some(i - 1);
        }
        prev_y = p.y;
    }
    let Some(up_low) = up_low else {
        return false;
    };
    let hi = ring[up_hi];
    let mut down_low = up_hi;
    loop {
        down_low = (down_low + 1) % n;
        if down_low == up_hi || ring[down_low].y != hi.y {
            break;
        }
    }
    let down_hi = if down_low > 0 { down_low - 1 } else { n - 1 };
    let (dl, dh, ul) = (ring[down_low], ring[down_hi], ring[up_low]);
    if hi == dh {
        if ul == hi || dl == hi || ul == dl {
            return false;
        }
        orientation_index(ul, hi, dl) == 1
    } else {
        dh.x - hi.x < 0.0
    }
}

#[derive(Default)]
struct CentroidSum {
    base: Option<Xy>,
    cg3: Xy0,
    areasum2: f64,
    line_cent: Xy0,
    total_length: f64,
    pt_cent: Xy0,
    pt_count: usize,
}

#[derive(Default, Clone, Copy)]
struct Xy0 {
    x: f64,
    y: f64,
}

impl CentroidSum {
    fn add_triangle(&mut self, p0: Xy, p1: Xy, p2: Xy, positive: bool) {
        let sign = if positive { 1.0 } else { -1.0 };
        let cx = p0.x + p1.x + p2.x;
        let cy = p0.y + p1.y + p2.y;
        let a2 = (p1.x - p0.x) * (p2.y - p0.y) - (p2.x - p0.x) * (p1.y - p0.y);
        self.cg3.x += sign * a2 * cx;
        self.cg3.y += sign * a2 * cy;
        self.areasum2 += sign * a2;
    }

    fn add_line_segments(&mut self, pts: &[Xy]) {
        let mut line_len = 0.0;
        for w in pts.windows(2) {
            let (dx, dy) = (w[1].x - w[0].x, w[1].y - w[0].y);
            let seg = tm_core::math::sqrt(dx * dx + dy * dy);
            if seg == 0.0 {
                continue;
            }
            line_len += seg;
            let midx = (w[0].x + w[1].x) / 2.0;
            self.line_cent.x += seg * midx;
            let midy = (w[0].y + w[1].y) / 2.0;
            self.line_cent.y += seg * midy;
        }
        self.total_length += line_len;
        if line_len == 0.0 && !pts.is_empty() {
            self.pt_count += 1;
            self.pt_cent.x += pts[0].x;
            self.pt_cent.y += pts[0].y;
        }
    }

    fn add_ring(&mut self, pts: &[Xy], shell: bool) {
        if pts.is_empty() {
            return;
        }
        if shell {
            self.base = Some(pts[0]);
        }
        let ccw = is_ccw(pts);
        let positive = if shell { !ccw } else { ccw };
        let base = self.base.unwrap_or(pts[0]);
        for w in pts.windows(2) {
            self.add_triangle(base, w[0], w[1], positive);
        }
        self.add_line_segments(pts);
    }
}

/// Centroid of a (multi)polygon given as polygons of closed rings, by the
/// GEOS/JTS method. `None` for an empty geometry.
pub fn centroid(polygons: &[Polygon]) -> Option<Xy> {
    let mut s = CentroidSum::default();
    for poly in polygons {
        for (r, ring) in poly.iter().enumerate() {
            s.add_ring(ring, r == 0);
        }
    }
    if s.areasum2.abs() > 0.0 {
        Some(Xy {
            x: s.cg3.x / 3.0 / s.areasum2,
            y: s.cg3.y / 3.0 / s.areasum2,
        })
    } else if s.total_length > 0.0 {
        Some(Xy {
            x: s.line_cent.x / s.total_length,
            y: s.line_cent.y / s.total_length,
        })
    } else if s.pt_count > 0 {
        Some(Xy {
            x: s.pt_cent.x / s.pt_count as f64,
            y: s.pt_cent.y / s.pt_count as f64,
        })
    } else {
        None
    }
}

/// Great-circle distance in meters, AequilibraE's `haversine` in NumPy's
/// order of operations (`utils/geo_utils.py:12-21`).
pub fn haversine(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    let r = PI / 180.0; // NumPy's deg2rad factor, NPY_PI / 180.0
    let (lon1, lat1, lon2, lat2) = (lon1 * r, lat1 * r, lon2 * r, lat2 * r);
    let dlon = lon2 - lon1;
    let dlat = lat2 - lat1;
    let s1 = tm_core::math::sin(dlat / 2.0);
    let s2 = tm_core::math::sin(dlon / 2.0);
    let a = s1 * s1 + tm_core::math::cos(lat1) * tm_core::math::cos(lat2) * (s2 * s2);
    let c = 2.0 * libm::asin(tm_core::math::sqrt(a));
    HAVERSINE_RADIUS_M * c
}

/// Squared planar distance, summed as SciPy's KD-tree and `minkowski_distance` sum it.
pub fn dist2(a: Xy, b: Xy) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

/// Planar distance, sqrt(dx*dx + dy*dy).
pub fn dist(a: Xy, b: Xy) -> f64 {
    tm_core::math::sqrt(dist2(a, b))
}

/// Index of the nearest point of `points` to `q`, and its distance, or
/// `None` when no point is strictly closer than `upper_bound`
/// (`KDTree.query(k=1, distance_upper_bound=...)`). On an exact tie the
/// lower index wins, an assumption: SciPy's choice depends on its tree.
pub fn nearest(points: &[Xy], q: Xy, upper_bound: f64) -> Option<(usize, f64)> {
    let ub2 = if upper_bound.is_finite() {
        upper_bound * upper_bound
    } else {
        f64::INFINITY
    };
    let mut best: Option<(usize, f64)> = None;
    for (i, p) in points.iter().enumerate() {
        let d2 = dist2(q, *p);
        if d2 < ub2 && best.is_none_or(|(_, b)| d2 < b) {
            best = Some((i, d2));
        }
    }
    best.map(|(i, d2)| (i, tm_core::math::sqrt(d2)))
}

/// Distance from each point to its second-nearest point of the same set,
/// itself being the first (`KDTree.query(points, k=[2])`), infinite when
/// fewer than two points lie strictly within `upper_bound`.
pub fn second_nearest_distances(points: &[Xy], upper_bound: f64) -> Vec<f64> {
    let ub2 = if upper_bound.is_finite() {
        upper_bound * upper_bound
    } else {
        f64::INFINITY
    };
    points
        .iter()
        .map(|&q| {
            let (mut first, mut second) = (f64::INFINITY, f64::INFINITY);
            for p in points {
                let d2 = dist2(q, *p);
                if d2 >= ub2 {
                    continue;
                }
                if d2 < first {
                    second = first;
                    first = d2;
                } else if d2 < second {
                    second = d2;
                }
            }
            if second.is_finite() {
                tm_core::math::sqrt(second)
            } else {
                f64::INFINITY
            }
        })
        .collect()
}

/// Indices of `points` within `radius` of `q`, ascending
/// (`KDTree.query_ball_point`, which compares squared distances with the
/// squared radius and sorts multi-point results).
pub fn within(points: &[Xy], q: Xy, radius: f64) -> Vec<usize> {
    let r2 = radius * radius;
    points
        .iter()
        .enumerate()
        .filter(|(_, p)| dist2(**p, q) <= r2)
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_mercator_known_points_and_round_trip() {
        let p = to_web_mercator(0.0, 0.0);
        assert_eq!((p.x, p.y), (0.0, 0.0));
        // 180 degrees east is pi * a.
        let p = to_web_mercator(180.0, 0.0);
        assert!((p.x - PI * WEBMERC_A).abs() < 1e-6);
        let p = to_web_mercator(-71.34, -29.95);
        let (lon, lat) = from_web_mercator(p);
        assert!((lon + 71.34).abs() < 1e-12 && (lat + 29.95).abs() < 1e-12);
    }

    fn sq(ccw: bool) -> Vec<Xy> {
        let mut pts = vec![
            Xy { x: 0.0, y: 0.0 },
            Xy { x: 2.0, y: 0.0 },
            Xy { x: 2.0, y: 2.0 },
            Xy { x: 0.0, y: 2.0 },
        ];
        if !ccw {
            pts.reverse();
        }
        let first = pts[0];
        pts.push(first);
        pts
    }

    #[test]
    fn orientation_of_squares() {
        assert!(is_ccw(&sq(true)));
        assert!(!is_ccw(&sq(false)));
    }

    #[test]
    fn centroid_of_square_with_hole_either_orientation() {
        for (shell_ccw, hole_ccw) in [(true, false), (false, true), (true, true)] {
            let shell = sq(shell_ccw);
            let hole: Vec<Xy> = sq(hole_ccw)
                .into_iter()
                .map(|p| Xy {
                    x: p.x * 0.5 + 1.0,
                    y: p.y * 0.5 + 1.0,
                })
                .collect();
            let c = centroid(&[vec![shell, hole]]).unwrap();
            // Area 4 at (1,1) less area 1 at (1.5,1.5): (4 - 1.5) / 3.
            assert!((c.x - 2.5 / 3.0).abs() < 1e-12, "{c:?}");
            assert!((c.y - 2.5 / 3.0).abs() < 1e-12);
        }
    }

    #[test]
    fn degenerate_centroids_fall_back_to_lines_and_points() {
        let line = vec![
            Xy { x: 0.0, y: 0.0 },
            Xy { x: 4.0, y: 0.0 },
            Xy { x: 0.0, y: 0.0 },
        ];
        let c = centroid(&[vec![line]]).unwrap();
        assert_eq!((c.x, c.y), (2.0, 0.0));
        let point = vec![Xy { x: 3.0, y: 5.0 }; 4];
        let c = centroid(&[vec![point]]).unwrap();
        assert_eq!((c.x, c.y), (3.0, 5.0));
        assert!(centroid(&[]).is_none());
    }

    #[test]
    fn haversine_quarter_meridian() {
        let d = haversine(0.0, 0.0, 0.0, 90.0);
        assert!((d - HAVERSINE_RADIUS_M * PI / 2.0).abs() < 1e-6);
        assert_eq!(haversine(10.0, 20.0, 10.0, 20.0), 0.0);
    }

    #[test]
    fn neighbor_queries() {
        let pts = [
            Xy { x: 0.0, y: 0.0 },
            Xy { x: 3.0, y: 4.0 },
            Xy { x: 3.0, y: 4.0 },
            Xy { x: 10.0, y: 0.0 },
        ];
        assert_eq!(
            nearest(&pts, Xy { x: 3.0, y: 3.0 }, f64::INFINITY),
            Some((1, 1.0))
        );
        assert_eq!(nearest(&pts, Xy { x: 3.0, y: 3.0 }, 1.0), None);
        let d = second_nearest_distances(&pts, f64::INFINITY);
        assert_eq!(d, vec![5.0, 0.0, 0.0, 65f64.sqrt()]);
        assert_eq!(
            second_nearest_distances(&pts, 2.0),
            vec![f64::INFINITY, 0.0, 0.0, f64::INFINITY]
        );
        assert_eq!(within(&pts, Xy { x: 0.0, y: 0.0 }, 5.0), vec![0, 1, 2]);
    }
}

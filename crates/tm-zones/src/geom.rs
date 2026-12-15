//! Plane geometry on longitude and latitude: polygons with holes,
//! point-in-polygon, areas, and a local projection to meters.
//!
//! Every calculation here is deterministic: sums run in a fixed order and the
//! one trigonometric call goes through the `libm` crate, so the same input
//! gives the same bits on any machine.

use serde::{Deserialize, Serialize};
use tm_data::geo::EARTH_RADIUS_M;
use tm_data::region::LonLat;
use tm_data::tiger::Ring;

/// Meters per degree of arc on the sphere `tm_data` uses.
pub const M_PER_DEG: f64 = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;

/// Square meters per acre (international acre, exactly 4046.8564224).
pub const M2_PER_ACRE: f64 = 4_046.856_422_4;

/// A polygon: one exterior ring and its holes, each ring closed (first point
/// repeated at the end) as TIGER/Line publishes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Polygon {
    pub exterior: Vec<LonLat>,
    pub holes: Vec<Vec<LonLat>>,
}

/// A bounding box in degrees.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BBox {
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
}

impl BBox {
    pub fn empty() -> Self {
        Self {
            min_lon: f64::INFINITY,
            min_lat: f64::INFINITY,
            max_lon: f64::NEG_INFINITY,
            max_lat: f64::NEG_INFINITY,
        }
    }
    pub fn add(&mut self, p: LonLat) {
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
    pub fn of_polygons(polys: &[Polygon]) -> Self {
        let mut b = Self::empty();
        for p in polys {
            for &q in &p.exterior {
                b.add(q);
            }
        }
        b
    }
}

/// A local equirectangular projection to meters, centered on one latitude.
/// Accurate to well under one percent across a county-sized region.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalProjection {
    kx: f64,
}

impl LocalProjection {
    pub fn new(lat0: f64) -> Self {
        Self {
            kx: libm::cos(lat0.to_radians()) * M_PER_DEG,
        }
    }
    /// The point in meters east and north of longitude 0 and the equator,
    /// scaled for the projection's latitude.
    pub fn xy(&self, p: LonLat) -> (f64, f64) {
        (p.lon * self.kx, p.lat * M_PER_DEG)
    }
    pub fn distance_m(&self, a: LonLat, b: LonLat) -> f64 {
        let (ax, ay) = self.xy(a);
        let (bx, by) = self.xy(b);
        ((ax - bx) * (ax - bx) + (ay - by) * (ay - by)).sqrt()
    }
}

/// Twice the signed area of a ring in square degrees (positive when
/// counterclockwise). Summed in ring order.
pub fn ring_signed_area2(ring: &[LonLat]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        s += a.lon * b.lat - b.lon * a.lat;
    }
    s
}

/// Even-odd test of a point against one ring. A point exactly on an edge may
/// fall either way; the result is still the same on every machine.
pub fn ring_contains(ring: &[LonLat], p: LonLat) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        if (a.lat > p.lat) != (b.lat > p.lat) {
            let x = (b.lon - a.lon) * (p.lat - a.lat) / (b.lat - a.lat) + a.lon;
            if p.lon < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

impl Polygon {
    pub fn contains(&self, p: LonLat) -> bool {
        ring_contains(&self.exterior, p) && !self.holes.iter().any(|h| ring_contains(h, p))
    }

    /// Area in square meters under a projection.
    pub fn area_m2(&self, proj: &LocalProjection) -> f64 {
        let ring_area = |r: &[LonLat]| -> f64 {
            let pts: Vec<(f64, f64)> = r.iter().map(|&q| proj.xy(q)).collect();
            let n = pts.len();
            let mut s = 0.0;
            for i in 0..n {
                let (a, b) = (pts[i], pts[(i + 1) % n]);
                s += a.0 * b.1 - b.0 * a.1;
            }
            (s / 2.0).abs()
        };
        ring_area(&self.exterior) - self.holes.iter().map(|h| ring_area(h)).sum::<f64>()
    }
}

/// True when any polygon of a multipolygon contains the point.
pub fn multipolygon_contains(polys: &[Polygon], p: LonLat) -> bool {
    polys.iter().any(|q| q.contains(p))
}

/// Groups TIGER/Line rings into polygons. Each hole joins the exterior ring
/// that contains the most of its points, and the smaller ring on a tie (an
/// island inside a lake). One point is not enough: a hole often starts at a
/// point where it touches the outer ring, and a point on a ring can test as
/// outside it. A hole no exterior contains any point of (which a valid
/// shapefile never has) is kept as an exterior of its own.
pub fn polygons_from_rings(rings: &[Ring]) -> Vec<Polygon> {
    let mut polys: Vec<Polygon> = rings
        .iter()
        .filter(|r| r.exterior)
        .map(|r| Polygon {
            exterior: r.points.clone(),
            holes: Vec::new(),
        })
        .collect();
    let areas: Vec<f64> = polys
        .iter()
        .map(|p| ring_signed_area2(&p.exterior).abs())
        .collect();
    for r in rings.iter().filter(|r| !r.exterior) {
        if r.points.is_empty() {
            continue;
        }
        // (points of the hole inside the exterior, exterior index).
        let mut best: Option<(usize, usize)> = None;
        // Only the true exteriors: a stray hole kept as a polygon is not one.
        for (i, p) in polys.iter().enumerate().take(areas.len()) {
            let inside = r
                .points
                .iter()
                .filter(|&&q| ring_contains(&p.exterior, q))
                .count();
            if inside == 0 {
                continue;
            }
            let better = match best {
                None => true,
                Some((n, b)) => inside > n || (inside == n && areas[i] < areas[b]),
            };
            if better {
                best = Some((inside, i));
            }
        }
        match best {
            Some((_, i)) => polys[i].holes.push(r.points.clone()),
            None => polys.push(Polygon {
                exterior: r.points.clone(),
                holes: Vec::new(),
            }),
        }
    }
    polys
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn ll(lon: f64, lat: f64) -> LonLat {
        LonLat { lon, lat }
    }

    /// A closed axis-aligned square ring, clockwise as shapefiles store outer rings.
    pub(crate) fn square(lon0: f64, lat0: f64, size: f64) -> Vec<LonLat> {
        vec![
            ll(lon0, lat0),
            ll(lon0, lat0 + size),
            ll(lon0 + size, lat0 + size),
            ll(lon0 + size, lat0),
            ll(lon0, lat0),
        ]
    }

    #[test]
    fn point_in_polygon_with_hole() {
        let rings = vec![
            Ring {
                exterior: true,
                points: square(-73.2, 44.4, 0.2),
            },
            Ring {
                exterior: false,
                points: square(-73.15, 44.45, 0.05),
            },
            Ring {
                exterior: true,
                points: square(-72.0, 44.0, 0.1),
            },
        ];
        let polys = polygons_from_rings(&rings);
        assert_eq!(polys.len(), 2);
        assert_eq!(polys[0].holes.len(), 1);
        assert!(polys[0].contains(ll(-73.19, 44.41)));
        assert!(!polys[0].contains(ll(-73.12, 44.47)), "inside the hole");
        assert!(!polys[0].contains(ll(-73.3, 44.5)));
        assert!(multipolygon_contains(&polys, ll(-71.95, 44.05)));
        let b = BBox::of_polygons(&polys);
        assert_eq!((b.min_lon, b.max_lat), (-73.2, 44.6));
    }

    /// A hole that touches the outer ring at its first point is still a
    /// hole. Two of the 14 holes in the 2026 Virginia block groups start
    /// this way (block groups 511910102003 and 518000751032, read
    /// 2026-11-15); taken as polygons of their own they would put the
    /// enclosed area inside the zone.
    #[test]
    fn hole_touching_the_outer_ring_stays_a_hole() {
        let rings = vec![
            Ring {
                exterior: true,
                points: square(0.0, 0.0, 1.0),
            },
            Ring {
                exterior: false,
                points: vec![ll(1.0, 0.5), ll(0.6, 0.3), ll(0.6, 0.7), ll(1.0, 0.5)],
            },
        ];
        assert!(
            !ring_contains(&rings[0].points, ll(1.0, 0.5)),
            "the premise: the hole's first point tests as outside the outer ring"
        );
        let polys = polygons_from_rings(&rings);
        assert_eq!(polys.len(), 1, "the hole is not a polygon of its own");
        assert_eq!(polys[0].holes.len(), 1);
        assert!(!multipolygon_contains(&polys, ll(0.8, 0.5)), "in the hole");
        assert!(multipolygon_contains(&polys, ll(0.2, 0.5)));
        // A hole belongs to the ring that holds most of its points, and to
        // the smaller ring when two hold them all (an island in a lake).
        let nested = vec![
            Ring {
                exterior: true,
                points: square(0.0, 0.0, 10.0),
            },
            Ring {
                exterior: true,
                points: square(4.0, 4.0, 2.0),
            },
            Ring {
                exterior: false,
                points: square(4.5, 4.5, 1.0).into_iter().rev().collect(),
            },
        ];
        let polys = polygons_from_rings(&nested);
        assert_eq!((polys[0].holes.len(), polys[1].holes.len()), (0, 1));
        // A ring marked as a hole that lies in no outer ring is kept as a
        // polygon, as before.
        let stray = vec![
            Ring {
                exterior: true,
                points: square(0.0, 0.0, 1.0),
            },
            Ring {
                exterior: false,
                points: square(5.0, 5.0, 1.0),
            },
        ];
        assert_eq!(polygons_from_rings(&stray).len(), 2);
    }

    #[test]
    fn projected_area_matches_known_square() {
        // 0.01 degree square at the equator: (0.01 * M_PER_DEG)^2.
        let p = Polygon {
            exterior: square(0.0, 0.0, 0.01),
            holes: vec![],
        };
        let a = p.area_m2(&LocalProjection::new(0.0));
        let expect = (0.01 * M_PER_DEG) * (0.01 * M_PER_DEG);
        assert!((a - expect).abs() < 1e-6 * expect, "{a} vs {expect}");
        // At 60 degrees north the east-west scale halves.
        let a60 = p.area_m2(&LocalProjection::new(60.0));
        assert!((a60 / a - 0.5).abs() < 1e-12, "{}", a60 / a);
        assert!((M2_PER_ACRE - 4046.8564224).abs() < 1e-12);
    }
}

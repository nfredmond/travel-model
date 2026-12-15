//! The two geometric tests AequilibraE's sub-area analysis makes with
//! GeoPandas and Shapely (GEOS), reproduced exactly:
//!
//! - **Gateway links**: `links.crosses(subarea.union_all().boundary)`
//!   (`paths/sub_area.py:47`). For two lines, GEOS's `crosses` is the DE-9IM
//!   pattern `0********`: the interiors of the two lines meet, and they meet
//!   only in points, never along a stretch of positive length
//!   (`IntersectionMatrix::isCrosses` for dimensions 1 and 1). The interior
//!   of an open link is the link minus its two end points. A polygon's
//!   boundary is a set of closed rings, which have no end points (the mod-2
//!   rule), so every point of a ring is interior. Three consequences a
//!   planner should know: a link that only ends on the boundary does not
//!   cross it; a link that touches the boundary at one point between its
//!   ends, without going through, does cross it; and a link that runs along
//!   the boundary for any length does not cross it, wherever else it meets
//!   the boundary.
//! - **Interior nodes**: `nodes.sjoin(subarea, how="inner")`
//!   (`paths/sub_area.py:50`), whose default predicate is `intersects`: a
//!   node inside the polygon or on its boundary.
//!
//! A polygon is given as its rings: the exterior first, then any holes, each
//! a list of `(x, y)` vertices (closing the ring is optional). Inside is
//! decided by the even-odd rule over all rings, which equals Shapely's
//! inside for a valid polygon. Several polygons are allowed when they do not
//! overlap or touch; `union_all` would merge ones that do, which this module
//! does not do.
//!
//! Every test is decided by exact orientation signs (Shewchuk's adaptive
//! `orient2d` idea: a floating-point filter, then an exact expansion), and by
//! exact coordinate comparisons, so results do not depend on rounding. The
//! exact path uses only IEEE addition, subtraction, and multiplication
//! (Dekker's product, Knuth's sum), and is exact as long as products of
//! coordinate differences neither overflow nor fall below about 1e-290,
//! which holds for any projected or geographic coordinates.

/// A 2-D point `(x, y)`.
pub type Point = (f64, f64);

/// Knuth's two-sum: `a + b = s + e` exactly.
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let bv = s - a;
    let av = s - bv;
    (s, (a - av) + (b - bv))
}

/// `a - b = d + e` exactly.
fn two_diff(a: f64, b: f64) -> (f64, f64) {
    let d = a - b;
    let bv = a - d;
    let av = d + bv;
    (d, (a - av) + (bv - b))
}

/// Veltkamp's split of a double into two 26-bit halves.
fn split(a: f64) -> (f64, f64) {
    let c = 134_217_729.0 * a; // 2^27 + 1
    let big = c - a;
    let hi = c - big;
    (hi, a - hi)
}

/// Dekker's product: `a * b = p + e` exactly.
fn two_product(a: f64, b: f64) -> (f64, f64) {
    let p = a * b;
    let (ahi, alo) = split(a);
    let (bhi, blo) = split(b);
    let err = alo * blo - (((p - ahi * bhi) - alo * bhi) - ahi * blo);
    (p, err)
}

/// Shewchuk's GROW-EXPANSION: add `b` to a non-overlapping expansion kept in
/// increasing order of magnitude.
fn grow(e: &mut Vec<f64>, b: f64) {
    let mut q = b;
    for x in e.iter_mut() {
        let (s, h) = two_sum(q, *x);
        *x = h;
        q = s;
    }
    e.push(q);
}

/// Sign of `(ax - cx) * (by - cy) - (ay - cy) * (bx - cx)`: positive when
/// `a`, `b`, `c` turn counterclockwise, negative clockwise, zero when they
/// are collinear. Exact.
pub fn orient2d(a: Point, b: Point, c: Point) -> i8 {
    let detleft = (a.0 - c.0) * (b.1 - c.1);
    let detright = (a.1 - c.1) * (b.0 - c.0);
    let det = detleft - detright;
    // Shewchuk's ccwerrboundA = (3 + 16 eps) eps, eps = 2^-53.
    const EPS: f64 = 1.110_223_024_625_156_5e-16;
    const BOUND: f64 = (3.0 + 16.0 * EPS) * EPS;
    let detsum = detleft.abs() + detright.abs();
    if det.abs() > BOUND * detsum {
        return sign(det);
    }
    // Exact: each difference is a two-term expansion, each product of two
    // such expansions four exact products.
    let (acx, acx_e) = two_diff(a.0, c.0);
    let (bcy, bcy_e) = two_diff(b.1, c.1);
    let (acy, acy_e) = two_diff(a.1, c.1);
    let (bcx, bcx_e) = two_diff(b.0, c.0);
    let mut e: Vec<f64> = Vec::with_capacity(17);
    for (x, y, s) in [
        (acx, bcy, 1.0),
        (acx, bcy_e, 1.0),
        (acx_e, bcy, 1.0),
        (acx_e, bcy_e, 1.0),
        (acy, bcx, -1.0),
        (acy, bcx_e, -1.0),
        (acy_e, bcx, -1.0),
        (acy_e, bcx_e, -1.0),
    ] {
        let (p, err) = two_product(x, y);
        grow(&mut e, s * p);
        grow(&mut e, s * err);
    }
    // The largest component of a non-overlapping expansion carries its sign.
    e.iter().rev().find(|&&v| v != 0.0).map_or(0, |&v| sign(v))
}

fn sign(x: f64) -> i8 {
    if x > 0.0 {
        1
    } else if x < 0.0 {
        -1
    } else {
        0
    }
}

/// `p` lies on the closed segment `[a, b]`, exactly.
fn on_segment(a: Point, b: Point, p: Point) -> bool {
    orient2d(a, b, p) == 0
        && a.0.min(b.0) <= p.0
        && p.0 <= a.0.max(b.0)
        && a.1.min(b.1) <= p.1
        && p.1 <= a.1.max(b.1)
}

/// How a ring edge meets a link segment.
enum Meet {
    None,
    /// Overlap of positive length (dimension 1).
    Overlap,
    /// A crossing strictly inside both segments.
    Proper,
    /// Common points that are end points of one of the two segments.
    Points(Vec<Point>),
}

/// Intersection of closed segments `[p1, p2]` (a link segment) and `[q1, q2]`
/// (a ring edge), neither of zero length.
fn meet(p1: Point, p2: Point, q1: Point, q2: Point) -> Meet {
    let o1 = orient2d(p1, p2, q1);
    let o2 = orient2d(p1, p2, q2);
    if o1 == 0 && o2 == 0 {
        // Collinear: compare along the axis on which the link segment varies.
        let axis = |p: Point| if p1.0 != p2.0 { p.0 } else { p.1 };
        let (lo1, hi1) = (axis(p1).min(axis(p2)), axis(p1).max(axis(p2)));
        let (lo2, hi2) = (axis(q1).min(axis(q2)), axis(q1).max(axis(q2)));
        let lo = lo1.max(lo2);
        let hi = hi1.min(hi2);
        if lo < hi {
            return Meet::Overlap;
        }
        if lo > hi {
            return Meet::None;
        }
        // One shared point, an end point of both.
        let pts: Vec<Point> = [q1, q2, p1, p2]
            .into_iter()
            .filter(|&p| axis(p) == lo)
            .take(1)
            .collect();
        return Meet::Points(pts);
    }
    let o3 = orient2d(q1, q2, p1);
    let o4 = orient2d(q1, q2, p2);
    if o1 * o2 < 0 && o3 * o4 < 0 {
        return Meet::Proper;
    }
    let mut pts = Vec::new();
    if o1 == 0 && on_segment(p1, p2, q1) {
        pts.push(q1);
    }
    if o2 == 0 && on_segment(p1, p2, q2) {
        pts.push(q2);
    }
    if o3 == 0 && on_segment(q1, q2, p1) {
        pts.push(p1);
    }
    if o4 == 0 && on_segment(q1, q2, p2) {
        pts.push(p2);
    }
    if pts.is_empty() {
        Meet::None
    } else {
        Meet::Points(pts)
    }
}

/// The edges of a ring, closing it if needed and skipping zero-length edges.
fn ring_edges(ring: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    let n = ring.len();
    (0..n).filter_map(move |i| {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        (a != b).then_some((a, b))
    })
}

/// Shapely's `line.crosses(boundary)` for a link polyline against polygon
/// rings: the line's interior meets the rings in at least one point and
/// nowhere along a stretch of positive length.
pub fn line_crosses_rings(line: &[Point], rings: &[Vec<Point>]) -> bool {
    if line.len() < 2 {
        return false;
    }
    let (first, last) = (line[0], line[line.len() - 1]);
    let closed = first == last;
    // A point of the line is interior unless it is an end of an open line.
    let interior = |p: Point| closed || (p != first && p != last);
    let mut touches_interior = false;
    for w in line.windows(2) {
        let (p1, p2) = (w[0], w[1]);
        if p1 == p2 {
            continue;
        }
        for ring in rings {
            for (q1, q2) in ring_edges(ring) {
                match meet(p1, p2, q1, q2) {
                    Meet::None => {}
                    Meet::Overlap => return false,
                    Meet::Proper => touches_interior = true,
                    Meet::Points(pts) => {
                        if pts.into_iter().any(interior) {
                            touches_interior = true;
                        }
                    }
                }
            }
        }
    }
    touches_interior
}

/// Shapely's `point.intersects(polygon)`: inside by the even-odd rule over
/// all rings, or on any ring.
pub fn point_intersects_polygon(p: Point, rings: &[Vec<Point>]) -> bool {
    let mut inside = false;
    for ring in rings {
        for (a, b) in ring_edges(ring) {
            if on_segment(a, b, p) {
                return true;
            }
            // Crossing rule with half-open spans in y, decided by exact orientation.
            if (a.1 <= p.1) != (b.1 <= p.1) {
                let o = orient2d(a, b, p);
                let upward = b.1 > a.1;
                if (upward && o > 0) || (!upward && o < 0) {
                    inside = !inside;
                }
            }
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact reference for coordinates on a 2^-20 grid: scaled to integers,
    /// the determinant fits in an i128.
    fn orient_grid(a: (i64, i64), b: (i64, i64), c: (i64, i64)) -> i8 {
        let d = i128::from(a.0 - c.0) * i128::from(b.1 - c.1)
            - i128::from(a.1 - c.1) * i128::from(b.0 - c.0);
        d.signum() as i8
    }

    fn to_f(p: (i64, i64)) -> Point {
        (p.0 as f64 / 1_048_576.0, p.1 as f64 / 1_048_576.0)
    }

    #[test]
    fn orientation_matches_integer_reference_near_degeneracy() {
        // Points near a long line with large offsets, where the plain
        // floating-point determinant cancels.
        let base: i64 = 101_000_000_000;
        let mut checked = 0;
        for k in -3i64..=3 {
            for t in [1i64, 7, 1_000_003, 999_999_937] {
                let a = (base, base + 1);
                let b = (base + 3 * t, base + 1 + 2 * t);
                let c = (base + 3 * (t / 2), base + 1 + 2 * (t / 2) + k);
                let want = orient_grid(a, b, c);
                assert_eq!(
                    orient2d(to_f(a), to_f(b), to_f(c)),
                    want,
                    "{a:?} {b:?} {c:?}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 28);
        // Points on y = x are collinear whatever their rounding.
        assert_eq!(orient2d((0.1, 0.1), (0.2, 0.2), (0.3, 0.3)), 0);
        // One unit in the last place above the line at 24.
        let s = orient2d((0.5, 0.5), (12.0, 12.0), (24.0, 24.0 + f64::EPSILON * 16.0));
        assert_eq!(s, 1);
        // Shewchuk's classic failure of the plain determinant: points near
        // (0.5, 0.5) on a line through (12, 12) and (24, 24), one ulp apart.
        let ulp = f64::EPSILON / 2.0;
        for i in 0i32..8 {
            for j in 0..8 {
                let c = (0.5 + f64::from(i) * ulp, 0.5 + f64::from(j) * ulp);
                let want = (j - i).signum() as i8;
                assert_eq!(orient2d((12.0, 12.0), (24.0, 24.0), c), want, "{i} {j}");
            }
        }
    }

    #[test]
    fn crossing_cases() {
        let square = vec![vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)]];
        // Through the boundary.
        assert!(line_crosses_rings(&[(2.0, 2.0), (6.0, 2.0)], &square));
        // Ends on the boundary, from inside and from outside.
        assert!(!line_crosses_rings(&[(2.0, 2.0), (4.0, 2.0)], &square));
        assert!(!line_crosses_rings(&[(4.0, 2.0), (6.0, 2.0)], &square));
        // Touches a vertex of the ring between its ends without going in.
        assert!(line_crosses_rings(&[(3.0, 5.0), (5.0, 3.0)], &square));
        // Runs along an edge.
        assert!(!line_crosses_rings(&[(1.0, 0.0), (3.0, 0.0)], &square));
        // Runs along an edge and also crosses elsewhere: dimension 1 wins.
        assert!(!line_crosses_rings(
            &[(1.0, 0.0), (3.0, 0.0), (3.0, -2.0), (2.0, 2.0)],
            &square
        ));
        // Wholly inside or outside.
        assert!(!line_crosses_rings(&[(1.0, 1.0), (3.0, 3.0)], &square));
        assert!(!line_crosses_rings(&[(5.0, 5.0), (6.0, 6.0)], &square));
        // A middle vertex on the boundary is interior to the line.
        assert!(line_crosses_rings(
            &[(2.0, 2.0), (4.0, 2.0), (6.0, 2.0)],
            &square
        ));
    }

    #[test]
    fn point_cases() {
        let with_hole = vec![
            vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)],
            vec![(1.0, 1.0), (1.0, 3.0), (3.0, 3.0), (3.0, 1.0)],
        ];
        assert!(point_intersects_polygon((0.5, 0.5), &with_hole));
        assert!(!point_intersects_polygon((2.0, 2.0), &with_hole));
        assert!(point_intersects_polygon((1.0, 2.0), &with_hole)); // on the hole
        assert!(point_intersects_polygon((4.0, 4.0), &with_hole)); // a vertex
        assert!(point_intersects_polygon((4.0, 1.0), &with_hole)); // an edge
        assert!(!point_intersects_polygon((5.0, 1.0), &with_hole));
        assert!(!point_intersects_polygon((-1.0, 0.0), &with_hole)); // on an edge's line
    }
}

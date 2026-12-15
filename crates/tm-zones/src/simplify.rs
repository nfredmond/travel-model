//! Boundary simplification that keeps neighboring zones fitted together.
//!
//! Adjacent TIGER/Line block groups share the same vertices along their
//! common edge. Simplifying each polygon on its own would drop different
//! vertices on each side and open slivers and overlaps on the map. Instead,
//! every vertex where three or more edges meet (a junction) is pinned, each
//! ring is cut into chains between pinned vertices, and each chain is
//! simplified with the Douglas-Peucker method in one canonical direction. A
//! chain shared by two zones is therefore simplified the same way for both.
//!
//! A ring with no junction (an island, or a zone inside another zone's hole)
//! is pinned at its lowest vertex, which its twin ring shares. An exterior
//! ring that would shrink below a triangle is kept as published; a hole that
//! would is dropped.

use std::collections::{BTreeMap, BTreeSet};

use tm_data::region::LonLat;

use crate::geom::{LocalProjection, Polygon};

type Key = (u64, u64);

fn key(p: LonLat) -> Key {
    (p.lon.to_bits(), p.lat.to_bits())
}

/// A ring without its closing point and without repeated consecutive points.
fn open_ring(ring: &[LonLat]) -> Vec<LonLat> {
    let mut out: Vec<LonLat> = Vec::with_capacity(ring.len());
    for &p in ring {
        if out.last().is_none_or(|q| key(*q) != key(p)) {
            out.push(p);
        }
    }
    while out.len() > 1 && key(out[0]) == key(out[out.len() - 1]) {
        out.pop();
    }
    out
}

/// Perpendicular distance from `p` to segment `a`-`b`, in projected meters.
fn seg_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let (qx, qy) = if len2 == 0.0 {
        a
    } else {
        let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
        (a.0 + t * dx, a.1 + t * dy)
    };
    ((p.0 - qx) * (p.0 - qx) + (p.1 - qy) * (p.1 - qy)).sqrt()
}

/// Douglas-Peucker on an open polyline; returns which points to keep. The
/// first farthest point wins a tie.
fn douglas_peucker(xy: &[(f64, f64)], tol: f64) -> Vec<bool> {
    let n = xy.len();
    let mut keep = vec![false; n];
    if n == 0 {
        return keep;
    }
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((s, e)) = stack.pop() {
        if e <= s + 1 {
            continue;
        }
        let mut best = (0.0, s);
        for i in s + 1..e {
            let d = seg_dist(xy[i], xy[s], xy[e]);
            if d > best.0 {
                best = (d, i);
            }
        }
        if best.0 > tol {
            keep[best.1] = true;
            stack.push((s, best.1));
            stack.push((best.1, e));
        }
    }
    keep
}

/// Simplifies one chain in its canonical direction, so a chain and its
/// reverse give the same points.
fn simplify_chain(chain: &[LonLat], tol: f64, proj: &LocalProjection) -> Vec<LonLat> {
    if chain.len() <= 2 {
        return chain.to_vec();
    }
    let fwd: Vec<Key> = chain.iter().map(|&p| key(p)).collect();
    let rev: Vec<Key> = fwd.iter().rev().copied().collect();
    let reversed = rev < fwd;
    let canon: Vec<LonLat> = if reversed {
        chain.iter().rev().copied().collect()
    } else {
        chain.to_vec()
    };
    let xy: Vec<(f64, f64)> = canon.iter().map(|&p| proj.xy(p)).collect();
    let keep = douglas_peucker(&xy, tol);
    let mut out: Vec<LonLat> = canon
        .iter()
        .zip(&keep)
        .filter(|(_, k)| **k)
        .map(|(p, _)| *p)
        .collect();
    if reversed {
        out.reverse();
    }
    out
}

/// Simplifies every zone's polygons with a tolerance in meters. Input and
/// output are lists of polygons per zone, in the same order.
pub fn simplify_zones(
    zones: &[Vec<Polygon>],
    tolerance_m: f64,
    proj: &LocalProjection,
) -> Vec<Vec<Polygon>> {
    if tolerance_m <= 0.0 {
        return zones.to_vec();
    }
    // 1. Graph degree of every vertex over all rings.
    let mut neighbors: BTreeMap<Key, BTreeSet<Key>> = BTreeMap::new();
    let mut opened: Vec<Vec<Vec<Vec<LonLat>>>> = Vec::with_capacity(zones.len());
    for polys in zones {
        let mut zp = Vec::with_capacity(polys.len());
        for poly in polys {
            let mut rings = vec![open_ring(&poly.exterior)];
            rings.extend(poly.holes.iter().map(|h| open_ring(h)));
            for r in &rings {
                let n = r.len();
                for i in 0..n {
                    let (a, b) = (key(r[i]), key(r[(i + 1) % n]));
                    if a != b {
                        neighbors.entry(a).or_default().insert(b);
                        neighbors.entry(b).or_default().insert(a);
                    }
                }
            }
            zp.push(rings);
        }
        opened.push(zp);
    }
    let pinned = |p: LonLat| neighbors.get(&key(p)).is_none_or(|s| s.len() != 2);

    let simplify_ring = |r: &[LonLat]| -> Option<Vec<LonLat>> {
        let n = r.len();
        if n < 3 {
            return None;
        }
        let mut fixed: Vec<usize> = (0..n).filter(|&i| pinned(r[i])).collect();
        if fixed.is_empty() {
            let lowest = (0..n).min_by_key(|&i| key(r[i])).expect("ring not empty");
            fixed.push(lowest);
        }
        let mut out: Vec<LonLat> = Vec::new();
        for (fi, &start) in fixed.iter().enumerate() {
            let end = fixed[(fi + 1) % fixed.len()];
            let mut chain = vec![r[start]];
            let mut i = start;
            loop {
                i = (i + 1) % n;
                chain.push(r[i]);
                if i == end {
                    break;
                }
            }
            let s = simplify_chain(&chain, tolerance_m, proj);
            out.extend_from_slice(&s[..s.len() - 1]);
        }
        let distinct: BTreeSet<Key> = out.iter().map(|&p| key(p)).collect();
        if distinct.len() < 3 {
            return None;
        }
        out.push(out[0]);
        Some(out)
    };

    zones
        .iter()
        .zip(&opened)
        .map(|(polys, zp)| {
            polys
                .iter()
                .zip(zp)
                .map(|(poly, rings)| Polygon {
                    exterior: simplify_ring(&rings[0]).unwrap_or_else(|| poly.exterior.clone()),
                    holes: rings[1..].iter().filter_map(|h| simplify_ring(h)).collect(),
                })
                .collect()
        })
        .collect()
}

/// Number of points in a set of zones' polygons.
pub fn point_count(zones: &[Vec<Polygon>]) -> usize {
    zones
        .iter()
        .flatten()
        .map(|p| p.exterior.len() + p.holes.iter().map(Vec::len).sum::<usize>())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::tests::ll;
    use crate::geom::{M_PER_DEG, ring_contains};

    /// Two zones sharing a wiggly vertical edge at lon -73.0, with small
    /// wiggles (about 1 m) along the shared edge and a dent of about 160 m
    /// in zone A's west side.
    fn two_zones() -> Vec<Vec<Polygon>> {
        let wiggle: Vec<LonLat> = (0..=10)
            .map(|i| {
                ll(
                    -73.0 + if i % 2 == 1 { 0.00001 } else { 0.0 },
                    44.0 + 0.001 * i as f64,
                )
            })
            .collect();
        // Zone A: west of the edge. Exterior: down the west side (with the
        // dent), then up the shared edge.
        let mut a = vec![
            ll(-73.01, 44.01),
            ll(-73.01, 44.005),
            ll(-73.008, 44.005),
            ll(-73.01, 44.0049),
            ll(-73.01, 44.0),
        ];
        a.extend(wiggle.iter().copied());
        a.push(ll(-73.01, 44.01));
        // Zone B: east of the edge, the shared edge walked the other way.
        let mut b = vec![ll(-72.99, 44.0), ll(-72.99, 44.01)];
        b.extend(wiggle.iter().rev().copied());
        b.push(ll(-72.99, 44.0));
        vec![
            vec![Polygon {
                exterior: a,
                holes: vec![],
            }],
            vec![Polygon {
                exterior: b,
                holes: vec![],
            }],
        ]
    }

    fn keys(r: &[LonLat]) -> BTreeSet<Key> {
        r.iter().map(|&p| key(p)).collect()
    }

    #[test]
    fn shared_edges_simplify_identically() {
        let zones = two_zones();
        let proj = LocalProjection::new(44.0);
        let out = simplify_zones(&zones, 5.0, &proj);
        let a = &out[0][0].exterior;
        let b = &out[1][0].exterior;
        // Points on the shared edge (lon within 2 m of -73.0) are the same set in both zones.
        let on_edge = |r: &[LonLat]| -> BTreeSet<Key> {
            r.iter()
                .filter(|p| (p.lon + 73.0).abs() < 2.0 / M_PER_DEG)
                .map(|&p| key(p))
                .collect()
        };
        assert_eq!(on_edge(a), on_edge(b));
        // The 1 m wiggles are gone: only the edge's two junction ends remain.
        assert_eq!(on_edge(a).len(), 2, "{:?}", on_edge(a));
        // The 160 m dent in A's west side survives a 5 m tolerance...
        assert!(keys(a).contains(&key(ll(-73.008, 44.005))));
        // ...but not a 500 m one, while the corners do.
        let coarse = simplify_zones(&zones, 500.0, &proj);
        let ck = keys(&coarse[0][0].exterior);
        assert!(!ck.contains(&key(ll(-73.008, 44.005))));
        assert!(ck.contains(&key(ll(-73.01, 44.0))) && ck.contains(&key(ll(-73.01, 44.01))));
        // Rings stay closed.
        assert_eq!(key(a[0]), key(*a.last().unwrap()));
        assert!(point_count(&out) < point_count(&zones));
        // Zero tolerance changes nothing.
        assert_eq!(simplify_zones(&zones, 0.0, &proj), zones);
    }

    #[test]
    fn island_and_hole_stay_matched() {
        // Zone A has a hole; zone B fills it exactly. Neither ring has a junction.
        let circle = |r: f64| -> Vec<LonLat> {
            let mut v: Vec<LonLat> = (0..40)
                .map(|i| {
                    let t = i as f64 / 40.0 * std::f64::consts::TAU;
                    ll(-73.0 + r * libm::cos(t), 44.0 + r * libm::sin(t))
                })
                .collect();
            v.push(v[0]);
            v
        };
        let hole = circle(0.005);
        let mut hole_rev = hole.clone();
        hole_rev.reverse();
        let zones = vec![
            vec![Polygon {
                exterior: circle(0.02),
                holes: vec![hole_rev],
            }],
            vec![Polygon {
                exterior: hole.clone(),
                holes: vec![],
            }],
        ];
        let proj = LocalProjection::new(44.0);
        let out = simplify_zones(&zones, 20.0, &proj);
        assert_eq!(out[0][0].holes.len(), 1);
        assert_eq!(keys(&out[0][0].holes[0]), keys(&out[1][0].exterior));
        assert!(out[1][0].exterior.len() < hole.len());
        // A tolerance larger than the island keeps the island as published
        // and drops the hole rather than return a degenerate ring.
        let huge = simplify_zones(&zones, 5_000.0, &proj);
        assert_eq!(huge[1][0].exterior, hole);
        assert!(huge[0][0].holes.is_empty());
        // The simplified outer ring still contains the center of the hole.
        assert!(ring_contains(&out[0][0].exterior, ll(-73.0, 44.0)));
    }
}

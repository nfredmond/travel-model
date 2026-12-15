//! Independent polygon-to-trace construction. Ring orientation is immaterial.
//! Exact orientation predicates decide contacts; floating-point intersection
//! parameters order cuts. Unresolvable cuts, invalid rings and boundary overlap
//! return errors rather than guessing a side. No upstream geometry is copied.

use std::collections::BTreeMap;

use super::ordered::{Location, OrderedError, OrderedSubArea, Side, Trace};
use crate::geometry::{Point, orient2d, point_intersects_polygon};
use crate::graph::Graph;

fn error(link_id: Option<i64>, reason: impl Into<String>) -> OrderedError {
    OrderedError::Geometry {
        link_id,
        reason: reason.into(),
    }
}

fn on(a: Point, b: Point, p: Point) -> bool {
    orient2d(a, b, p) == 0
        && a.0.min(b.0) <= p.0
        && p.0 <= a.0.max(b.0)
        && a.1.min(b.1) <= p.1
        && p.1 <= a.1.max(b.1)
}

fn overlap(a: Point, b: Point, c: Point, d: Point) -> bool {
    if orient2d(a, b, c) != 0 || orient2d(a, b, d) != 0 {
        return false;
    }
    let axis = |p: Point| if a.0 != b.0 { p.0 } else { p.1 };
    axis(a).min(axis(b)).max(axis(c).min(axis(d))) < axis(a).max(axis(b)).min(axis(c).max(axis(d)))
}

fn meets(a: Point, b: Point, c: Point, d: Point) -> bool {
    let (x, y, z, w) = (
        orient2d(a, b, c),
        orient2d(a, b, d),
        orient2d(c, d, a),
        orient2d(c, d, b),
    );
    (x * y < 0 && z * w < 0) || on(a, b, c) || on(a, b, d) || on(c, d, a) || on(c, d, b)
}

fn edges(ring: &[Point]) -> impl Iterator<Item = (Point, Point)> + '_ {
    ring.iter()
        .copied()
        .zip(ring.iter().copied().cycle().skip(1))
        .take(ring.len())
}

fn valid_point(p: Point) -> bool {
    [p.0, p.1]
        .into_iter()
        .all(|v| v.is_finite() && v.abs() <= 1e100 && (v == 0.0 || v.abs() >= 1e-100))
}

fn valid_segment(a: Point, b: Point) -> bool {
    let span = (a.0 - b.0).abs().max((a.1 - b.1).abs());
    // The existing exact predicate documents its useful product range. Reject
    // coordinates outside a conservative segment-scale envelope.
    span >= 1e-140 && span.is_finite()
}

fn rings(input: &[Vec<Point>]) -> Result<Vec<Vec<Point>>, OrderedError> {
    if input.is_empty() {
        return Err(error(None, "polygon needs an exterior ring"));
    }
    let mut rings = input.to_vec();
    for (ri, r) in rings.iter_mut().enumerate() {
        if r.len() > 1 && r.first() == r.last() {
            r.pop();
        }
        if r.len() < 3 || r.iter().any(|&p| !valid_point(p)) {
            return Err(error(
                None,
                format!("ring {ri} needs at least three finite vertices within coordinate range"),
            ));
        }
        if edges(r).any(|(a, b)| !valid_segment(a, b)) {
            return Err(error(
                None,
                format!("ring {ri} has a zero-length or unresolved edge"),
            ));
        }
        if r.iter().all(|&p| orient2d(r[0], r[1], p) == 0) {
            return Err(error(None, format!("ring {ri} has no area")));
        }
        let es: Vec<_> = edges(r).collect();
        for i in 0..es.len() {
            for j in i + 1..es.len() {
                let (a, b) = es[i];
                let (c, d) = es[j];
                let adjacent = j == i + 1 || (i == 0 && j == es.len() - 1);
                if overlap(a, b, c, d) || (!adjacent && meets(a, b, c, d)) {
                    return Err(error(
                        None,
                        format!("ring {ri} self-intersects or overlaps"),
                    ));
                }
            }
        }
    }
    for i in 0..rings.len() {
        for j in i + 1..rings.len() {
            if edges(&rings[i]).any(|(a, b)| edges(&rings[j]).any(|(c, d)| meets(a, b, c, d))) {
                return Err(error(
                    None,
                    format!("rings {i} and {j} touch, cross or overlap"),
                ));
            }
            if i > 0
                && (point_intersects_polygon(rings[i][0], &[rings[j].clone()])
                    || point_intersects_polygon(rings[j][0], &[rings[i].clone()]))
            {
                return Err(error(None, "holes overlap or nest"));
            }
        }
    }
    for hole in &rings[1..] {
        if !point_intersects_polygon(hole[0], &rings[..1]) {
            return Err(error(None, "hole lies outside the exterior ring"));
        }
    }
    Ok(rings)
}

fn location(p: Point, rings: &[Vec<Point>]) -> Location {
    if rings.iter().any(|r| edges(r).any(|(a, b)| on(a, b, p))) {
        Location::Boundary
    } else if point_intersects_polygon(p, rings) {
        Location::Interior
    } else {
        Location::Exterior
    }
}

/// Decide the side of a ray immediately next to an exact boundary point.
/// At a convex ring vertex the ray must satisfy both incident half-planes;
/// at a reflex vertex either suffices. A hole reverses the polygon side.
/// This validates midpoint samples without using a coordinate epsilon.
fn adjacent_side(
    id: i64,
    p: Point,
    towards: Point,
    rings: &[Vec<Point>],
) -> Result<Side, OrderedError> {
    match location(p, rings) {
        Location::Interior => return Ok(Side::Interior),
        Location::Exterior => return Ok(Side::Exterior),
        Location::Boundary => {}
    }
    for (ri, r) in rings.iter().enumerate() {
        let vertex = r.iter().position(|&v| v == p);
        let edge = edges(r).find(|&(a, b)| on(a, b, p));
        if vertex.is_none() && edge.is_none() {
            continue;
        }
        let n = r.len();
        let extreme = (0..n)
            .min_by(|&i, &j| r[i].0.total_cmp(&r[j].0).then(r[i].1.total_cmp(&r[j].1)))
            .unwrap();
        let winding = orient2d(r[(extreme + n - 1) % n], r[extreme], r[(extreme + 1) % n]);
        if winding == 0 {
            return Err(error(
                Some(id),
                "ring orientation cannot be resolved at this coordinate precision",
            ));
        }
        let ring_inside = if let Some(i) = vertex {
            let before = r[(i + n - 1) % n];
            let after = r[(i + 1) % n];
            let left_before = orient2d(before, p, towards) == winding;
            let left_after = orient2d(p, after, towards) == winding;
            let turn = orient2d(before, p, after);
            if turn == 0 || turn == winding {
                left_before && left_after
            } else {
                left_before || left_after
            }
        } else {
            let (a, b) = edge.unwrap();
            orient2d(a, b, towards) == winding
        };
        return Ok(if ring_inside != (ri > 0) {
            Side::Interior
        } else {
            Side::Exterior
        });
    }
    Err(error(
        Some(id),
        "boundary adjacency cannot be resolved at this coordinate precision",
    ))
}

/// A proper intersection has no exact coordinate key. Contacts at shared
/// vertices do, so duplicate vertex cuts can be merged without merging two
/// distinct crossings that rounded to the same parameter.
type Cut = (f64, Option<Point>);

fn parameter(p: Point, a: Point, b: Point) -> f64 {
    if (b.0 - a.0).abs() >= (b.1 - a.1).abs() {
        (p.0 - a.0) / (b.0 - a.0)
    } else {
        (p.1 - a.1) / (b.1 - a.1)
    }
}

fn segment_sides(
    id: i64,
    p: Point,
    q: Point,
    rings: &[Vec<Point>],
) -> Result<Vec<Side>, OrderedError> {
    if !valid_segment(p, q) {
        return Err(error(
            Some(id),
            "zero-length or unresolved geometry segment",
        ));
    }
    let mut cuts: Vec<Cut> = vec![(0.0, Some(p)), (1.0, Some(q))];
    for r in rings {
        for (a, b) in edges(r) {
            if overlap(p, q, a, b) {
                return Err(error(
                    Some(id),
                    "positive-length polygon boundary overlap has no unique open side",
                ));
            }
            let (x, y, z, w) = (
                orient2d(p, q, a),
                orient2d(p, q, b),
                orient2d(a, b, p),
                orient2d(a, b, q),
            );
            if x * y < 0 && z * w < 0 {
                let u = (q.0 - p.0, q.1 - p.1);
                let v = (b.0 - a.0, b.1 - a.1);
                let ap = (a.0 - p.0, a.1 - p.1);
                let denominator = u.0 * v.1 - u.1 * v.0;
                let numerator = ap.0 * v.1 - ap.1 * v.0;
                let t = numerator / denominator;
                if !t.is_finite() || t <= 0.0 || t >= 1.0 {
                    return Err(error(
                        Some(id),
                        "intersection order cannot be resolved at this coordinate precision",
                    ));
                }
                cuts.push((t, None));
            } else {
                for vertex in [a, b] {
                    if on(p, q, vertex) {
                        let t = parameter(vertex, p, q);
                        if !t.is_finite() || !(0.0..=1.0).contains(&t) {
                            return Err(error(
                                Some(id),
                                "boundary contact cannot be resolved at this coordinate precision",
                            ));
                        }
                        cuts.push((t, Some(vertex)));
                    }
                }
                // A link endpoint on the interior of a ring edge is already a cut.
            }
        }
    }
    cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut unique: Vec<Cut> = Vec::new();
    for cut in cuts {
        if let Some(last) = unique.last()
            && last.0 == cut.0
        {
            if last.1.is_some() && last.1 == cut.1 {
                continue;
            }
            return Err(error(
                Some(id),
                "distinct boundary cuts collapse at this coordinate precision",
            ));
        }
        unique.push(cut);
    }
    let mut raw_sides = Vec::new();
    for pair in unique.windows(2) {
        let (lo, hi) = (pair[0].0, pair[1].0);
        let t = lo + (hi - lo) / 2.0;
        if t <= lo || t >= hi {
            return Err(error(
                Some(id),
                "interior interval cannot be resolved at this coordinate precision",
            ));
        }
        let middle = (p.0 + t * (q.0 - p.0), p.1 + t * (q.1 - p.1));
        let side = match location(middle, rings) {
            Location::Interior => Side::Interior,
            Location::Exterior => Side::Exterior,
            Location::Boundary => {
                return Err(error(
                    Some(id),
                    "interval rounds onto the boundary; side is ambiguous",
                ));
            }
        };
        raw_sides.push(side);
    }
    for (i, cut) in unique.iter().enumerate() {
        let mismatch = if let Some(point) = cut.1 {
            (i > 0 && raw_sides[i - 1] != adjacent_side(id, point, p, rings)?)
                || (i < raw_sides.len() && raw_sides[i] != adjacent_side(id, point, q, rings)?)
        } else {
            i > 0 && i < raw_sides.len() && raw_sides[i - 1] == raw_sides[i]
        };
        if mismatch {
            return Err(error(
                Some(id),
                "crossing or vertex intervals cannot be resolved at this coordinate precision",
            ));
        }
    }
    let mut sides = Vec::new();
    for side in raw_sides {
        if sides.last() != Some(&side) {
            sides.push(side);
        }
    }
    Ok(sides)
}

impl OrderedSubArea {
    /// Construct native traces from one valid polygon, its optional holes,
    /// and original A-to-B link polylines. Ring closure and orientation are
    /// optional. Hole interiors are exterior; every ring boundary is neutral.
    /// Tangencies have no crossing unless the open side actually changes.
    /// Boundary overlaps, invalid rings, mismatched endpoints, unsupported
    /// coordinate scales and unresolved intersection cuts return explicit errors.
    /// Finite input coordinate magnitudes must be zero or 1e-100 through 1e100;
    /// this conservative envelope keeps the exact predicates in their range.
    /// Missing link geometry remains an unrepresented movement during extraction.
    /// This runs entirely in Rust and requires no Python or GIS dependency.
    pub fn from_polygon(
        graph: &Graph,
        links: &[(i64, Vec<Point>)],
        nodes: &[(i64, Point)],
        polygon: &[Vec<Point>],
    ) -> Result<Self, OrderedError> {
        let rings = rings(polygon)?;
        let mut coords = BTreeMap::new();
        for &(id, p) in nodes {
            if !valid_point(p) || coords.insert(id, p).is_some() {
                return Err(error(
                    None,
                    format!("duplicate, nonfinite or unsupported node coordinate {id}"),
                ));
            }
        }
        let locations: Vec<_> = nodes
            .iter()
            .map(|&(id, p)| (id, location(p, &rings)))
            .collect();
        let mut by_link: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
        for i in 0..graph.num_links {
            by_link.entry(graph.edges.link_id[i]).or_default().push(i);
        }
        let mut traces = Vec::new();
        let mut seen = BTreeMap::new();
        for (id, line) in links {
            if seen.insert(*id, ()).is_some() {
                return Err(error(Some(*id), "duplicate link geometry"));
            }
            if line.len() < 2 || line.iter().any(|&p| !valid_point(p)) {
                return Err(error(
                    Some(*id),
                    "link needs at least two finite vertices within coordinate range",
                ));
            }
            let directed = by_link
                .get(id)
                .ok_or_else(|| error(Some(*id), "geometry link is absent from graph"))?;
            for &i in directed {
                let a = graph.all_nodes[graph.edges.a_node[i] as usize];
                let b = graph.all_nodes[graph.edges.b_node[i] as usize];
                let (start, end) = if graph.edges.direction[i] > 0 {
                    (line[0], *line.last().unwrap())
                } else {
                    (*line.last().unwrap(), line[0])
                };
                if coords.get(&a) != Some(&start) || coords.get(&b) != Some(&end) {
                    return Err(error(
                        Some(*id),
                        "geometry endpoints differ from directed graph node coordinates",
                    ));
                }
            }
            let mut sides = Vec::new();
            for pair in line.windows(2) {
                for side in segment_sides(*id, pair[0], pair[1], &rings)? {
                    if sides.last() != Some(&side) {
                        sides.push(side);
                    }
                }
            }
            for &i in directed {
                let mut sides = sides.clone();
                if graph.edges.direction[i] < 0 {
                    sides.reverse();
                }
                traces.push((
                    *id * i64::from(graph.edges.direction[i]),
                    Trace::Known(sides),
                ));
            }
        }
        Self::new(graph, &locations, &traces)
    }
}

//! Speeds for links with no posted speed, and the grouping of signal nodes
//! into intersections.
//!
//! **Typical posted speeds.** A link with no `maxspeed` tag takes the typical
//! posted speed of the region's own tagged links of the same facility class:
//! the length-weighted median, taken separately for links in rural zones and
//! in other zones when each group has at least
//! [`defaults::TYPICAL_SPEED_MIN_MILES`] miles on
//! [`defaults::TYPICAL_SPEED_MIN_WAYS`] ways, else for the class as a whole.
//! The link then gets its free-flow speed from FHWA's posted-speed equation,
//! like a tagged link. A class with too small a sample falls back to MTC's
//! table ([`defaults::mtc_free_flow_mph`]).
//!
//! This rule was chosen by a hold-out test on Chittenden County, Vermont,
//! and Nevada County, California (`tests/holdout_speeds.rs`, run
//! 2026-11-15): hiding one fifth of the posted speeds at a time, its mean
//! absolute error in free-flow speed was 3.2 and 4.2 mph, against 8.5 and
//! 10.3 mph for the FHWA example table and 5.9 and 9.1 mph for MTC's table.
//! The test can only score links that carry a tag; untagged links may differ
//! from tagged ones in ways it cannot see.
//!
//! **Ramps** do not use the rule. Posted speeds tagged on ramps often repeat
//! the freeway's limit (in Nevada County the median on 13.4 tagged miles is
//! 65 mph), so a ramp with no tag takes MTC's ramp speed.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::osm::OsmNetworkData;

use crate::defaults::{self, AreaType, FacilityClass};
use crate::geom::haversine_m;
use crate::tags;

/// The typical posted speed of one group of links.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypicalSpeed {
    pub class: FacilityClass,
    /// `Some(true)`: links in rural zones. `Some(false)`: links in other
    /// zones. `None`: every link of the class.
    pub rural: Option<bool>,
    /// Miles of links inside the region that carry a posted speed.
    pub tagged_miles: f64,
    /// OpenStreetMap ways those miles come from.
    pub tagged_ways: u64,
    /// Length-weighted median posted speed, mph. `None` when the sample is
    /// below the minimum, so the group is not used.
    pub posted_mph: Option<f64>,
}

impl TypicalSpeed {
    pub fn group_label(&self) -> String {
        match self.rural {
            Some(true) => format!("rural {}", self.class.label()),
            Some(false) => format!("non-rural {}", self.class.label()),
            None => format!("{}, all zones", self.class.label()),
        }
    }
}

/// One tagged segment: what the typical speeds are taken from.
pub(crate) struct SpeedSample {
    pub class: FacilityClass,
    pub rural: bool,
    pub posted_mph: f64,
    pub meters: f64,
    pub way: i64,
}

/// Classes that take a typical posted speed (every road class but ramps).
pub const TYPICAL_SPEED_CLASSES: [FacilityClass; 5] = [
    FacilityClass::Freeway,
    FacilityClass::Expressway,
    FacilityClass::Arterial,
    FacilityClass::Collector,
    FacilityClass::Local,
];

/// Typical posted speeds by class and area group, in a fixed order. Sums run
/// over samples sorted by speed, way, and length, so the result does not
/// depend on the order the samples arrive in.
pub(crate) fn typical_speeds(samples: &[SpeedSample]) -> Vec<TypicalSpeed> {
    let mut out = Vec::new();
    for class in TYPICAL_SPEED_CLASSES {
        for rural in [Some(false), Some(true), None] {
            let mut v: Vec<(f64, i64, f64)> = samples
                .iter()
                .filter(|s| s.class == class && rural.is_none_or(|r| s.rural == r))
                .map(|s| (s.posted_mph, s.way, s.meters))
                .collect();
            v.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then(a.1.cmp(&b.1))
                    .then(a.2.total_cmp(&b.2))
            });
            let mut total = 0.0;
            for x in &v {
                total += x.2;
            }
            let mut ways: Vec<i64> = v.iter().map(|x| x.1).collect();
            ways.sort_unstable();
            ways.dedup();
            let miles = total / defaults::METERS_PER_MILE;
            let enough = miles >= defaults::TYPICAL_SPEED_MIN_MILES
                && ways.len() >= defaults::TYPICAL_SPEED_MIN_WAYS;
            let mut median = None;
            if enough {
                let mut run = 0.0;
                for x in &v {
                    run += x.2;
                    if run >= total / 2.0 {
                        median = Some(x.0);
                        break;
                    }
                }
            }
            out.push(TypicalSpeed {
                class,
                rural,
                tagged_miles: miles,
                tagged_ways: ways.len() as u64,
                posted_mph: median,
            });
        }
    }
    out
}

/// The typical posted speed for a class in an area type: the class's group
/// for rural or other zones when it has a sample, else the class as a whole.
/// Returns the speed and the group it came from.
pub fn typical_posted(
    list: &[TypicalSpeed],
    class: FacilityClass,
    area: AreaType,
) -> Option<(f64, Option<bool>)> {
    let rural = area == AreaType::Rural;
    for want in [Some(rural), None] {
        if let Some(t) = list.iter().find(|t| t.class == class && t.rural == want)
            && let Some(p) = t.posted_mph
        {
            return Some((p, want));
        }
    }
    None
}

/// Free-flow speed, mph, of an unsignalized link of this class and area type
/// with no posted speed: the typical posted speed through FHWA's equation,
/// or MTC's table when the region has no sample (and for ramps). The second
/// value is true when the region's own tagged links set it.
pub fn default_free_flow_mph(
    list: &[TypicalSpeed],
    class: FacilityClass,
    area: AreaType,
) -> (f64, bool) {
    if class != FacilityClass::Ramp
        && let Some((p, _)) = typical_posted(list, class, area)
    {
        return (defaults::free_flow_from_posted_mph(p), true);
    }
    let class = if class == FacilityClass::Connector {
        FacilityClass::Local
    } else {
        class
    };
    (
        defaults::mtc_free_flow_mph(class, area).expect("every road class is in the MTC table"),
        false,
    )
}

/// Groups traffic signal nodes that lie within
/// [`defaults::SIGNAL_CLUSTER_M`] of one another (directly or through other
/// signal nodes) into intersections. Returns, for each node of
/// `osm.nodes`, 0 when it is not a signal and otherwise 1 plus its
/// intersection's number; the count of signal nodes; and the count of
/// intersections. Numbers follow node order, so the result is the same on
/// every run.
pub(crate) fn signal_clusters(osm: &OsmNetworkData) -> (Vec<u32>, u64, u64) {
    let sig: Vec<usize> = (0..osm.nodes.len())
        .filter(|&i| tags::signal(&osm.nodes[i].tags).is_some())
        .collect();
    let mut cluster = vec![0u32; osm.nodes.len()];
    if sig.is_empty() {
        return (cluster, 0, 0);
    }
    // Grid cells at least as large as the distance, in both directions.
    const M_PER_DEG: f64 = 111_195.0;
    let max_lat = sig
        .iter()
        .map(|&i| osm.nodes[i].lonlat().lat.abs())
        .fold(0.0, f64::max)
        .min(89.0);
    let cell_lat = defaults::SIGNAL_CLUSTER_M / M_PER_DEG;
    let cell_lon = defaults::SIGNAL_CLUSTER_M
        / (M_PER_DEG * libm::cos(max_lat * std::f64::consts::PI / 180.0));
    let cell = |i: usize| {
        let p = osm.nodes[i].lonlat();
        (
            (p.lat / cell_lat).floor() as i64,
            (p.lon / cell_lon).floor() as i64,
        )
    };
    let mut grid: BTreeMap<(i64, i64), Vec<usize>> = BTreeMap::new();
    for (k, &i) in sig.iter().enumerate() {
        grid.entry(cell(i)).or_default().push(k);
    }
    // Union-find over positions in `sig`; the root is the lowest position.
    let mut parent: Vec<usize> = (0..sig.len()).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    for (k, &i) in sig.iter().enumerate() {
        let (cy, cx) = cell(i);
        for dy in -1..=1 {
            for dx in -1..=1 {
                let Some(others) = grid.get(&(cy + dy, cx + dx)) else {
                    continue;
                };
                for &m in others {
                    if m <= k {
                        continue;
                    }
                    let d = haversine_m(osm.nodes[i].lonlat(), osm.nodes[sig[m]].lonlat());
                    if d <= defaults::SIGNAL_CLUSTER_M {
                        let (a, b) = (find(&mut parent, k), find(&mut parent, m));
                        if a != b {
                            let (lo, hi) = (a.min(b), a.max(b));
                            parent[hi] = lo;
                        }
                    }
                }
            }
        }
    }
    let mut number = vec![0u32; sig.len()];
    let mut next = 0u32;
    for k in 0..sig.len() {
        let r = find(&mut parent, k);
        if r == k {
            next += 1;
            number[k] = next;
        } else {
            number[k] = number[r];
        }
        cluster[sig[k]] = number[k];
    }
    (cluster, sig.len() as u64, u64::from(next))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(class: FacilityClass, rural: bool, mph: f64, miles: f64, way: i64) -> SpeedSample {
        SpeedSample {
            class,
            rural,
            posted_mph: mph,
            meters: miles * defaults::METERS_PER_MILE,
            way,
        }
    }

    #[test]
    fn median_is_weighted_by_length_and_needs_a_minimum_sample() {
        let mut v = Vec::new();
        // Non-rural local streets: 12 ways of 1 mile at 25 mph, 3 at 35 mph.
        for w in 0..12 {
            v.push(s(FacilityClass::Local, false, 25.0, 1.0, w));
        }
        for w in 12..15 {
            v.push(s(FacilityClass::Local, false, 35.0, 1.0, w));
        }
        // Rural local roads: only 3 ways, 6 miles: below the way minimum.
        for w in 20..23 {
            v.push(s(FacilityClass::Local, true, 45.0, 2.0, w));
        }
        let t = typical_speeds(&v);
        let get = |rural| {
            t.iter()
                .find(|x| x.class == FacilityClass::Local && x.rural == rural)
                .unwrap()
        };
        assert_eq!(get(Some(false)).posted_mph, Some(25.0));
        assert_eq!(get(Some(false)).tagged_ways, 15);
        assert!((get(Some(false)).tagged_miles - 15.0).abs() < 1e-9);
        assert_eq!(get(Some(true)).posted_mph, None, "3 ways is too few");
        // All zones: 12 miles at 25, 3 at 35, 6 at 45; half of 21 is 10.5.
        assert_eq!(get(None).posted_mph, Some(25.0));
        // A rural local road falls back to the class as a whole.
        assert_eq!(
            typical_posted(&t, FacilityClass::Local, AreaType::Rural),
            Some((25.0, None))
        );
        assert_eq!(
            typical_posted(&t, FacilityClass::Local, AreaType::Suburban),
            Some((25.0, Some(false)))
        );
        // No collector sample at all: MTC's table.
        assert_eq!(
            typical_posted(&t, FacilityClass::Collector, AreaType::Rural),
            None
        );
        assert_eq!(
            default_free_flow_mph(&t, FacilityClass::Collector, AreaType::Rural),
            (35.0, false)
        );
        assert_eq!(
            default_free_flow_mph(&t, FacilityClass::Local, AreaType::Suburban),
            (0.79 * 25.0 + 12.0, true)
        );
        // Ramps never use the rule.
        assert_eq!(
            default_free_flow_mph(&t, FacilityClass::Ramp, AreaType::Suburban),
            (40.0, false)
        );
        // The order of the samples does not matter.
        v.reverse();
        assert_eq!(typical_speeds(&v), t);
    }
}

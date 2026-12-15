//! Walking: zone to stop (access), stop to zone (egress), and stop to stop
//! (transfer) links.
//!
//! The links are a plain table, [`WalkLinks`], so a street-network version
//! can replace the straight-line estimate built here without touching the
//! router. The estimate is great-circle distance times a circuity factor,
//! walked at a fixed speed, up to a maximum walking distance.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Mean Earth radius in meters (IUGG R1), the value `tm-data` uses.
pub const EARTH_RADIUS_M: f64 = 6_371_008.8;

/// Meters in a statute mile.
pub const METERS_PER_MILE: f64 = 1_609.344;

/// Great-circle distance in meters (haversine formula), with the software
/// `libm` sine, cosine, and arcsine so it has the same bits on every
/// operating system.
pub fn haversine_m(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let s1 = libm::sin(dp / 2.0);
    let s2 = libm::sin(dl / 2.0);
    let h = s1 * s1 + libm::cos(p1) * libm::cos(p2) * s2 * s2;
    2.0 * EARTH_RADIUS_M * libm::asin(h.sqrt().min(1.0))
}

/// A zone and the point that stands for it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    pub id: i64,
    /// WGS84 or NAD83 degrees (they differ by about a meter in the US).
    pub lon: f64,
    pub lat: f64,
}

/// Settings for the straight-line walk estimate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WalkParams {
    /// Meters per second.
    pub speed_mps: f64,
    /// Walking distance divided by straight-line distance.
    pub circuity: f64,
    /// Longest walk from a zone to a stop, or a stop to a zone, in walking
    /// meters (after circuity).
    pub max_access_m: f64,
    /// Longest walk between two stops, in walking meters (after circuity).
    pub max_transfer_m: f64,
}

/// 3 miles per hour: MTC Travel Model One's transit path builder
/// (`parameters walkspeed = 3` in TransitSkims.job) and the donor pack
/// (`walkSpeed: 3.00` in tour_mode_choice.yaml and trip_mode_choice.yaml).
pub const DEFAULT_WALK_SPEED_MPH: f64 = 3.0;

/// 1.259: the median, across 40 US cities, of mean walking-route circuity
/// (Boeing 2019, Table 1; city means range from 1.142 in Manhattan to 1.487
/// in Salem, Massachusetts). Those routes average several kilometers; short
/// access walks may be more circuitous.
pub const DEFAULT_CIRCUITY: f64 = 1.259;

/// 0.667 miles: the donor pack's `longWalk` constant (tour_mode_choice.yaml),
/// MTC's outer limit of walk access to transit. MTC Travel Model One splits
/// each zone into the share of activity within a short walk of transit
/// ("defined as one-third of a mile"), the share within a long walk
/// ("two-thirds of a mile"), and the share that "cannot be accessed on foot
/// from transit" (MTC modeling wiki, WalkAccessBuffers page, 2012-01-27,
/// read 2026-11-15), so activity beyond two-thirds of a mile has no walk
/// access in TM1.
///
/// Two differences remain, both deferred. TM1 applies the limit to shares
/// of a zone's activity; here a zone is in or out as a whole, by the walk
/// from its one point. And the limit here is a walking distance, about 0.53
/// miles in a straight line after the circuity factor, where TM1's name for
/// the file ("buffers") suggests straight-line distance.
/// `[VERIFY: whether TM1 measures the one-third and two-thirds miles in a
/// straight line or along the network]`
pub const DEFAULT_MAX_ACCESS_MILES: f64 = 0.667;

/// 0.75 miles: MTC Travel Model One builds stop-to-stop transfer links
/// "between any two transit stations or bus stops that are within 0.75 miles
/// of each other" (TransitNetworkCoding wiki page). The same page says
/// generated links "are given the distance that is traced from the
/// background highway network, as opposed to the straight-line distance",
/// so the limit is a network distance; here it limits the walking distance,
/// the straight-line distance times the circuity factor.
pub const DEFAULT_MAX_TRANSFER_MILES: f64 = 0.75;

impl Default for WalkParams {
    fn default() -> Self {
        Self {
            speed_mps: DEFAULT_WALK_SPEED_MPH * METERS_PER_MILE / 3_600.0,
            circuity: DEFAULT_CIRCUITY,
            max_access_m: DEFAULT_MAX_ACCESS_MILES * METERS_PER_MILE,
            max_transfer_m: DEFAULT_MAX_TRANSFER_MILES * METERS_PER_MILE,
        }
    }
}

/// One walking link to a stop.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WalkLink {
    /// Timetable stop index.
    pub stop: u32,
    /// Walking time in whole seconds.
    pub seconds: u32,
    /// Walking distance in meters.
    pub meters: f64,
}

/// The walking table the router uses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WalkLinks {
    /// Per zone, the stops it can walk to, sorted by stop.
    pub access: Vec<Vec<WalkLink>>,
    /// Per zone, the stops it can be reached from on foot, sorted by stop.
    pub egress: Vec<Vec<WalkLink>>,
    /// Per stop, the other stops within transfer walking distance, sorted.
    pub transfers: Vec<Vec<WalkLink>>,
    /// How the table was built, for the notices.
    pub method: String,
}

/// Point pairs within `max_straight_m`, found with a grid of cells at least
/// that size. Returns, for each `a`, the (b index, straight meters) pairs
/// sorted by b.
pub(crate) fn near_pairs(
    a: &[(f64, f64)],
    b: &[(f64, f64)],
    max_straight_m: f64,
) -> Vec<Vec<(u32, f64)>> {
    let mut out = vec![Vec::new(); a.len()];
    if b.is_empty() || a.is_empty() || max_straight_m <= 0.0 {
        return out;
    }
    let max_abs_lat = b
        .iter()
        .chain(a)
        .map(|p| p.1.abs())
        .fold(0.0f64, f64::max)
        .min(89.0);
    let m_per_deg = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
    let cell_lat = max_straight_m / m_per_deg * 1.01;
    let cell_lon = cell_lat / libm::cos(max_abs_lat.to_radians());
    let key = |p: (f64, f64)| {
        (
            (p.0 / cell_lon).floor() as i64,
            (p.1 / cell_lat).floor() as i64,
        )
    };
    let mut grid: BTreeMap<(i64, i64), Vec<u32>> = BTreeMap::new();
    for (i, &p) in b.iter().enumerate() {
        grid.entry(key(p)).or_default().push(i as u32);
    }
    for (i, &p) in a.iter().enumerate() {
        let (cx, cy) = key(p);
        let mut v = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(cands) = grid.get(&(cx + dx, cy + dy)) {
                    for &j in cands {
                        let q = b[j as usize];
                        let d = haversine_m(p.0, p.1, q.0, q.1);
                        if d <= max_straight_m {
                            v.push((j, d));
                        }
                    }
                }
            }
        }
        v.sort_by_key(|x| x.0);
        out[i] = v;
    }
    out
}

impl WalkLinks {
    /// Straight-line estimate: great-circle distance times `circuity`,
    /// walked at `speed_mps`, kept up to the maximum walking distances.
    /// `stops` are (longitude, latitude) in timetable order.
    pub fn straight_line(zones: &[Zone], stops: &[(f64, f64)], p: &WalkParams) -> WalkLinks {
        let link = |stop: u32, straight: f64| {
            let meters = straight * p.circuity;
            WalkLink {
                stop,
                seconds: (meters / p.speed_mps).round() as u32,
                meters,
            }
        };
        let zpts: Vec<(f64, f64)> = zones.iter().map(|z| (z.lon, z.lat)).collect();
        let access: Vec<Vec<WalkLink>> = near_pairs(&zpts, stops, p.max_access_m / p.circuity)
            .into_iter()
            .map(|v| v.into_iter().map(|(s, d)| link(s, d)).collect())
            .collect();
        let transfers: Vec<Vec<WalkLink>> = near_pairs(stops, stops, p.max_transfer_m / p.circuity)
            .into_iter()
            .enumerate()
            .map(|(i, v)| {
                v.into_iter()
                    .filter(|(s, _)| *s as usize != i)
                    .map(|(s, d)| link(s, d))
                    .collect()
            })
            .collect();
        WalkLinks {
            egress: access.clone(),
            access,
            transfers,
            method: format!(
                "straight-line distance times a circuity factor of {:.3}, walked at {:.2} miles per \
                 hour, up to {:.3} miles from a zone point to a stop and {:.2} miles between stops",
                p.circuity,
                p.speed_mps * 3_600.0 / METERS_PER_MILE,
                p.max_access_m / METERS_PER_MILE,
                p.max_transfer_m / METERS_PER_MILE
            ),
        }
    }

    /// Zones with at least one access link.
    pub fn zones_with_access(&self) -> usize {
        self.access.iter().filter(|v| !v.is_empty()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haversine_matches_a_known_distance() {
        // One degree of latitude on the IUGG mean sphere.
        let d = haversine_m(0.0, 0.0, 0.0, 1.0);
        assert!((d - 111_195.08).abs() < 0.01, "{d}");
        // Burlington, VT area: 0.01 degrees of longitude at 44.48 N.
        let e = haversine_m(-73.21, 44.48, -73.20, 44.48);
        assert!((e - 793.4).abs() < 0.5, "{e}");
    }

    #[test]
    fn straight_line_links_respect_limits_and_circuity() {
        let p = WalkParams::default();
        assert!((p.speed_mps - 1.341_12).abs() < 1e-9);
        assert!((p.max_access_m - 1_073.432).abs() < 0.01);
        // Stops 0, 500, and 1,000 m east of the zone point at the equator.
        let deg = |m: f64| m / 111_195.08;
        let stops = [(deg(500.0), 0.0), (deg(1_000.0), 0.0), (0.0, 0.0)];
        let zones = [Zone {
            id: 7,
            lon: 0.0,
            lat: 0.0,
        }];
        let w = WalkLinks::straight_line(&zones, &stops, &p);
        // 1,000 m straight is 1,259 m walking, past the 1,073 m limit.
        let got: Vec<(u32, u32)> = w.access[0].iter().map(|l| (l.stop, l.seconds)).collect();
        assert_eq!(
            got,
            vec![(0, 469), (2, 0)],
            "500 m x 1.259 / 1.34112 m/s = 469 s"
        );
        assert_eq!(w.egress, w.access);
        // Transfers: stop 0 reaches 1 and 2 (each 500 m straight); 1 and 2
        // are 1,000 m apart, 1,259 m walking, inside the 1,207 m limit? No.
        let t: Vec<Vec<u32>> = w
            .transfers
            .iter()
            .map(|v| v.iter().map(|l| l.stop).collect())
            .collect();
        assert_eq!(t, vec![vec![1, 2], vec![0], vec![0]]);
        assert_eq!(w.zones_with_access(), 1);
        assert!(w.method.contains("1.259"));
    }
}

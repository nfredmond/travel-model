//! Through trips: vehicles that enter at one station and leave at another.
//!
//! Each starting target uses this model's share by road class and population,
//! informed by the examples in NCHRP 716 ([`super::factors::through_share`]).
//! Counted freeway corridors can replace the initial targets at both ends
//! ([`super::corridor`]). The ordinary pairing rule requires a freeway,
//! expressway or principal arterial at each end, a heading separation
//! greater than [`super::factors::THROUGH_MIN_ANGLE_DEG`] and a drive path
//! in each direction. The class and angle restrictions are assumptions.
//! NCHRP 716 (Section 4.6.1, pp. 50 and 51) also suggests short, logical
//! paths involving lower-class roads. The model excludes these pairs.
//!
//! **Which pairs carry the trips.** The Fratar seed of each allowed pair is
//! Modlin's (1982) distribution equation ([`modlin_seed`], with the
//! coefficients in [`super::factors::ModlinEquation`]): a large term when
//! both stations are on the same numbered route ("route continuity"), and
//! a small one from the destination's through share and daily traffic
//! otherwise. Before decision 147 every allowed pair had a seed of 1, so a
//! station's through trips spread evenly over its partners and through
//! traffic crossed between Interstates on back roads. A pair whose Modlin
//! value is zero or below both ways carries no through trips.
//!
//! The trip table is balanced to the stations' through volumes by the
//! Fratar (iterative proportional) method in its symmetric form (see
//! [`balance_seeded`]): as many trips run each way between two stations, and the
//! trips from a station add to half its through volume (a station's daily
//! volume counts both directions). A station whose partners cannot absorb
//! its volume keeps a shortfall, which the run reports and returns to its
//! other traffic.

use serde::{Deserialize, Serialize};

use super::factors::{ModlinEquation, THROUGH_MIN_ANGLE_DEG, carries_through_trips};
use super::stations::{Station, cos_between};

/// Whether two stations are on the same numbered route (Modlin's route
/// continuity): their road keys (route number, or name when the road has
/// no number, lowercased) share a route, where a key such as `us 6;ct 12`
/// lists several. Stations without a key are not continuous with anything.
pub fn same_route(a: &Station, b: &Station) -> bool {
    let routes = |s: &Station| -> Vec<String> {
        s.road_key
            .as_deref()
            .unwrap_or("")
            .split(';')
            .map(|r| r.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|r| !r.is_empty())
            .collect()
    };
    let ra = routes(a);
    let rb = routes(b);
    ra.iter().any(|r| rb.contains(r))
}

/// Modlin's `Y_ij` for every ordered pair of stations, percent, not
/// clipped: the equation of the destination's class, with the
/// destination's through share in percent (`through_shares`, from
/// [`super::factors::through_share`]) and its share of the daily traffic
/// at all stations. `S x S`, `i * S + j`; the diagonal is 0.
pub fn modlin_percent(stations: &[Station], through_shares: &[f64]) -> Vec<f64> {
    let s = stations.len();
    let total_adt: f64 = stations.iter().map(|x| x.aadt.max(0.0)).sum();
    let mut y = vec![0.0; s * s];
    for (j, dj) in stations.iter().enumerate() {
        let Some(eq) = ModlinEquation::for_class(dj.class) else {
            continue;
        };
        let pttdes = 100.0 * through_shares.get(j).copied().unwrap_or(0.0);
        let adt_share = if total_adt > 0.0 {
            dj.aadt.max(0.0) / total_adt
        } else {
            0.0
        };
        for (i, oi) in stations.iter().enumerate() {
            if i != j {
                y[i * s + j] = eq.percent(pttdes, adt_share, same_route(oi, dj));
            }
        }
    }
    y
}

/// The symmetric Fratar seed of a pair from Modlin's values: the mean of
/// `Y_ij` and `Y_ji`, each clipped at zero below. Zero means the pair
/// carries no through trips. This program's judgment: Modlin's equations
/// give one direction at a time, and the table here is symmetric.
pub fn modlin_seed(y: &[f64], s: usize, i: usize, j: usize) -> f64 {
    0.5 * (y[i * s + j].max(0.0) + y[j * s + i].max(0.0))
}

/// Whether through trips may run between two stations (see the module
/// notes; the drive path is checked by the caller).
pub fn pair_allowed(a: &Station, b: &Station) -> bool {
    // cos(60 degrees); the constant states the angle.
    const COS_MIN: f64 = 0.5;
    debug_assert_eq!(THROUGH_MIN_ANGLE_DEG, 60.0);
    carries_through_trips(a.class)
        && carries_through_trips(b.class)
        && cos_between(a.heading, b.heading) < COS_MIN
}

/// The balanced through-trip table.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThroughTrips {
    /// Stations.
    pub stations: usize,
    /// Daily trips from station `i` to station `j`, `i * S + j`.
    pub trips: Vec<f64>,
    /// Each station's through volume asked for (both directions).
    pub target: Vec<f64>,
    /// What the balanced table gives each station (both directions).
    pub achieved: Vec<f64>,
    pub rounds: usize,
    /// Daily through trips (both directions) between stations on different
    /// routes (see [`same_route`]); set by the caller that knows the
    /// stations.
    #[serde(default)]
    pub different_route_trips: f64,
    /// Reserved direct cells with both gates' car and truck margins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corridor_mix: Vec<(usize, [f64; 3])>,
}

impl ThroughTrips {
    pub fn total(&self) -> f64 {
        self.trips.iter().sum()
    }
}

/// Balances a through-trip table to `target` over the pairs `allowed(i, j)`
/// allows, with a seed of one trip on every allowed pair (see
/// [`balance_seeded`]).
pub fn balance(target: &[f64], allowed: &dyn Fn(usize, usize) -> bool) -> ThroughTrips {
    balance_seeded(target, &|i, j| {
        if allowed(i, j) && allowed(j, i) {
            1.0
        } else {
            0.0
        }
    })
}

/// Through trips (daily, both directions) between stations on different
/// routes in `tt`.
pub fn different_route_trips(tt: &ThroughTrips, stations: &[Station]) -> f64 {
    let s = tt.stations;
    let mut v = 0.0;
    for i in 0..s {
        for j in 0..s {
            if i != j && !same_route(&stations[i], &stations[j]) {
                v += tt.trips[i * s + j];
            }
        }
    }
    v
}

/// Balances a through-trip table to `target` (daily, both directions, per
/// station) from `seed(i, j)`, which must be symmetric; a pair with a seed
/// of zero or below (or not finite) carries no trips.
///
/// The Fratar method kept symmetric: the seed on every pair; then, each
/// round, every row scaled to its station's target, every
/// column the same, and the table replaced by the mean of it and its
/// transpose, until every row is within 1e-10 of its target or 1,000 rounds
/// have run. Scaling never lets a cell exceed a station's target, so the
/// table stays finite whatever the targets. Where the targets cannot all
/// be met (a station whose partners carry less through traffic than it
/// does), the trips at any station over its target are then scaled down to
/// it, so no station carries more through traffic than its share of its
/// count.
pub fn balance_seeded(target: &[f64], seed: &dyn Fn(usize, usize) -> f64) -> ThroughTrips {
    let s = target.len();
    let half: Vec<f64> = target
        .iter()
        .map(|t| if t.is_finite() { 0.5 * t.max(0.0) } else { 0.0 })
        .collect();
    let mut t = vec![0.0; s * s];
    for i in 0..s {
        for j in 0..s {
            if i != j && half[i] > 0.0 && half[j] > 0.0 {
                let v = seed(i, j);
                if v.is_finite() && v > 0.0 {
                    t[i * s + j] = v;
                }
            }
        }
    }
    let row_sum = |t: &[f64], i: usize| -> f64 { t[i * s..(i + 1) * s].iter().sum() };
    let mut rounds = 0;
    for r in 1..=1000 {
        rounds = r;
        for i in 0..s {
            let sum = row_sum(&t, i);
            if sum > 0.0 {
                let f = half[i] / sum;
                for v in &mut t[i * s..(i + 1) * s] {
                    *v *= f;
                }
            }
        }
        for j in 0..s {
            let mut sum = 0.0;
            for i in 0..s {
                sum += t[i * s + j];
            }
            if sum > 0.0 {
                let f = half[j] / sum;
                for i in 0..s {
                    t[i * s + j] *= f;
                }
            }
        }
        for i in 0..s {
            for j in (i + 1)..s {
                let m = 0.5 * (t[i * s + j] + t[j * s + i]);
                t[i * s + j] = m;
                t[j * s + i] = m;
            }
        }
        let worst = (0..s)
            .filter(|&i| half[i] > 0.0 && row_sum(&t, i) > 0.0)
            .map(|i| (row_sum(&t, i) - half[i]).abs() / half[i])
            .fold(0.0, f64::max);
        if worst < 1e-10 {
            break;
        }
    }
    let achieved_of = |t: &[f64]| -> Vec<f64> {
        (0..s)
            .map(|i| {
                let mut v = 0.0;
                for j in 0..s {
                    v += t[i * s + j] + t[j * s + i];
                }
                v
            })
            .collect()
    };
    // No station over its target.
    for _ in 0..100 {
        let ach = achieved_of(&t);
        let f: Vec<f64> = (0..s)
            .map(|i| {
                if ach[i] > target[i] && ach[i] > 0.0 {
                    target[i] / ach[i]
                } else {
                    1.0
                }
            })
            .collect();
        if f.iter().all(|&x| x >= 1.0 - 1e-12) {
            break;
        }
        for i in 0..s {
            for j in 0..s {
                t[i * s + j] *= f[i].min(f[j]);
            }
        }
    }
    let achieved = achieved_of(&t);
    ThroughTrips {
        stations: s,
        trips: t,
        target: target.to_vec(),
        achieved,
        rounds,
        different_route_trips: 0.0,
        corridor_mix: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_balances_to_the_smaller_station() {
        // Two stations, 1,000 and 600 through vehicles a day. The table can
        // hold only 600 between them; the larger keeps a shortfall of 400.
        let tt = balance(&[1000.0, 600.0], &|_, _| true);
        assert!((tt.trips[1] - 300.0).abs() < 1e-6, "{:?}", tt.trips);
        assert!((tt.trips[2] - 300.0).abs() < 1e-6);
        assert!((tt.achieved[1] - 600.0).abs() < 1e-6);
        assert!((tt.achieved[0] - 600.0).abs() < 1e-6);
        assert_eq!(tt.trips[0], 0.0, "no trip from a station to itself");
    }

    #[test]
    fn three_stations_balance_exactly_when_they_can() {
        // Through volumes 1,000, 800, and 600: the unique symmetric table
        // with row sums 500, 400, 300 has t01 = 300, t02 = 200, t12 = 100.
        let tt = balance(&[1000.0, 800.0, 600.0], &|_, _| true);
        let t = |i: usize, j: usize| tt.trips[i * 3 + j];
        assert!((t(0, 1) - 300.0).abs() < 1e-6, "{:?}", tt.trips);
        assert!((t(0, 2) - 200.0).abs() < 1e-6);
        assert!((t(1, 2) - 100.0).abs() < 1e-6);
        assert!((t(1, 0) - t(0, 1)).abs() < 1e-12, "symmetric");
        for (a, b) in tt.achieved.iter().zip(&tt.target) {
            assert!((a - b).abs() < 1e-5);
        }
        assert!((tt.total() - 1200.0).abs() < 1e-5);
    }

    /// A station far larger than its only partners (I-80 against two
    /// small roads that lead the same way as each other) used to drive the
    /// balancing factors to infinity, and the table to not-a-number.
    #[test]
    fn targets_that_cannot_be_met_stay_finite_and_under_every_count() {
        let target = [1e6, 10.0, 10.0, 0.0];
        let tt = balance(&target, &|i, j| !matches!((i, j), (1, 2) | (2, 1)));
        assert!(
            tt.trips.iter().all(|v| v.is_finite() && *v >= 0.0),
            "{:?}",
            tt.trips
        );
        for (a, t) in tt.achieved.iter().zip(&target) {
            assert!(*a <= t + 1e-9, "{a} over {t}");
        }
        assert!((tt.achieved[1] - 10.0).abs() < 1e-6);
        assert!((tt.achieved[0] - 20.0).abs() < 1e-6);
    }

    #[test]
    fn disallowed_pairs_carry_nothing() {
        // Stations 0 and 1 lead the same way; only 2 pairs with them.
        let tt = balance(&[500.0, 500.0, 1000.0], &|i, j| {
            !matches!((i, j), (0, 1) | (1, 0))
        });
        assert_eq!(tt.trips[1], 0.0);
        assert_eq!(tt.trips[3], 0.0);
        assert!((tt.trips[2] - 250.0).abs() < 1e-6);
        assert!((tt.trips[5] - 250.0).abs() < 1e-6);
        // A station with no allowed partner gets nothing.
        let lone = balance(&[500.0, 500.0], &|_, _| false);
        assert_eq!(lone.total(), 0.0);
        assert_eq!(lone.achieved, vec![0.0, 0.0]);
    }

    fn station(key: &str, class: super::super::factors::StationClass, aadt: f64) -> Station {
        Station {
            id: 0,
            road: key.to_string(),
            side: "east".into(),
            class,
            class_from: String::new(),
            location: tm_roadnet::LonLat {
                lon: -72.0,
                lat: 41.9,
            },
            links: Vec::new(),
            nodes: Vec::new(),
            offset_m: (0.0, 0.0),
            count: None,
            aadt,
            single_unit: 0.0,
            combination: 0.0,
            volume_source: String::new(),
            road_key: Some(key.to_ascii_lowercase()),
            heading: (0.0, 0.0),
            from_outside_stretch: false,
            both_ends: false,
        }
    }

    #[test]
    fn route_continuity_reads_route_numbers() {
        use super::super::factors::StationClass::Freeway;
        let a = station("I 84", Freeway, 1.0);
        let b = station("i  84", Freeway, 1.0);
        let c = station("I 395", Freeway, 1.0);
        let d = station("US 6;CT 12", Freeway, 1.0);
        let e = station("CT 12", Freeway, 1.0);
        assert!(same_route(&a, &b));
        assert!(!same_route(&a, &c));
        assert!(same_route(&d, &e), "a road with two numbers");
        let mut none = station("x", Freeway, 1.0);
        none.road_key = None;
        assert!(!same_route(&none, &none.clone()));
    }

    #[test]
    fn modlin_values_follow_the_published_equations() {
        use super::super::factors::StationClass::{Collector, Freeway, PrincipalArterial};
        // Through shares 0.5 (freeway) and 0.1 (principal arterial), daily
        // traffic 30,000, 30,000, 10,000, and 30,000 (a collector).
        let st = [
            station("I 89", Freeway, 30_000.0),
            station("I 89", Freeway, 30_000.0),
            station("US 7", PrincipalArterial, 10_000.0),
            station("VT 15", Collector, 30_000.0),
        ];
        let y = modlin_percent(&st, &[0.5, 0.5, 0.1, 0.0]);
        let at = |i: usize, j: usize| y[i * 4 + j];
        // Interstate destination: -2.70 + 0.21 x 50 (+ 67.86 on one route).
        assert!((at(0, 1) - (-2.70 + 0.21 * 50.0 + 67.86)).abs() < 1e-12);
        assert!((at(2, 0) - (-2.70 + 0.21 * 50.0)).abs() < 1e-12);
        // Principal arterial destination: -7.40 + 0.55 x 10 + 45.62 x
        // 10,000 / 100,000.
        assert!((at(0, 2) - (-7.40 + 0.55 * 10.0 + 45.62 * 0.1)).abs() < 1e-12);
        // No equation for a collector, and nothing to itself.
        assert_eq!(at(0, 3), 0.0);
        assert_eq!(at(1, 1), 0.0);
        // The seed: the mean both ways, clipped at zero.
        let s01 = modlin_seed(&y, 4, 0, 1);
        assert!((s01 - at(0, 1)).abs() < 1e-12);
        assert!((modlin_seed(&y, 4, 0, 2) - 0.5 * (at(0, 2) + at(2, 0))).abs() < 1e-12);
        assert_eq!(modlin_seed(&y, 4, 0, 2), modlin_seed(&y, 4, 2, 0));
    }

    /// Northeastern Connecticut's case (decision 147): two Interstates, each
    /// with a station on each side. With a seed of 1 on every pair, half of
    /// each Interstate's through trips crossed to the other Interstate.
    /// Modlin's route continuity keeps most of them on their own road.
    #[test]
    fn through_trips_stay_on_their_route() {
        use super::super::factors::StationClass::Freeway;
        let st = [
            station("I 84", Freeway, 57_200.0),
            station("I 84", Freeway, 58_000.0),
            station("I 395", Freeway, 25_100.0),
            station("I 395", Freeway, 35_400.0),
        ];
        let shares = [0.518; 4];
        let target: Vec<f64> = st.iter().map(|s| s.aadt * 0.518).collect();
        let flat = balance(&target, &|_, _| true);
        let y = modlin_percent(&st, &shares);
        let seeded = balance_seeded(&target, &|i, j| modlin_seed(&y, 4, i, j));
        let flat_cross = different_route_trips(&flat, &st);
        let cross = different_route_trips(&seeded, &st);
        let share = |c: f64, t: &ThroughTrips| c / t.total();
        assert!(
            share(flat_cross, &flat) > 0.4,
            "{}",
            share(flat_cross, &flat)
        );
        assert!(share(cross, &seeded) < 0.2, "{}", share(cross, &seeded));
        // The stations' through volumes are still met where they can be.
        for (a, t) in seeded.achieved.iter().zip(&target) {
            assert!(*a <= t + 1e-6, "{a} over {t}");
        }
        assert!(
            (seeded.achieved[0] - target[0]).abs() / target[0] < 1e-6,
            "{:?}",
            seeded.achieved
        );
        // A zero seed both ways means no trips.
        let none = balance_seeded(&target, &|_, _| 0.0);
        assert_eq!(none.total(), 0.0);
    }
}

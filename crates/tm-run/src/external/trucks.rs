//! Commercial vehicles and trucks made inside the region, and the gravity
//! model that spreads trips over zones.
//!
//! **Generation.** Each zone's daily trip ends by class are the 1996 QRFM
//! rates ([`super::factors::truck_rates`]) times its jobs in four groups
//! and its households. Jobs come from LODES workplace counts by NAICS
//! sector (`CNS01` to `CNS20`): agriculture, mining, and construction
//! (NAICS 11, 21, 23); manufacturing, transportation, communications,
//! utilities, and wholesale trade (22, 31-33, 42, 48-49, 51); retail trade
//! (44-45); and office and services (52 to 92). QRFM states that a non-freight
//! truck's productions equal its attractions, so a zone's trip ends are its
//! origins and also its destinations.
//!
//! **Trips across the boundary.** Trucks counted at external stations with
//! one end inside the region also end at a zone. As NCHRP 716 does for
//! external-internal trips (Section 4.6.1, Step 5), the run subtracts those
//! trip ends from the zone's own generated trip ends before distributing
//! trips inside the region, so a truck is not counted twice.
//!
//! **Distribution.** The QRFM gravity model (third edition, Figure 34):
//! trips from `i` to `j` are `O(i) D(j) F(i, j) / sum over k of D(k) F(i, k)`,
//! with `F = exp(c t)` and the class's `c` (Table 36), `t` the congested
//! drive time.

use serde::{Deserialize, Serialize};
use tm_core::math;

use super::factors::{TruckClass, truck_rates};

/// LODES sectors in each QRFM employment group, as `CNS` column numbers.
pub const QRFM_GROUPS: [(&str, &[u8]); 4] = [
    ("agriculture, mining, and construction", &[1, 2, 4]),
    (
        "manufacturing, transportation, communications, utilities, and wholesale",
        &[3, 5, 6, 8, 9],
    ),
    ("retail trade", &[7]),
    (
        "office and services",
        &[10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20],
    ),
];

/// NCHRP 716 Table 4.4's employment groups: basic (NAICS 1 to 42 and 48 to
/// 51), retail (44-45), service (52 to 92).
pub const NCHRP_GROUPS: [(&str, &[u8]); 3] = [
    ("basic", &[1, 2, 3, 4, 5, 6, 8, 9]),
    ("retail", &[7]),
    ("service", &[10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]),
];

/// One zone's jobs by LODES sector (`CNS01` to `CNS20` at index 0 to 19)
/// and households.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ZoneActivity {
    pub jobs_by_sector: Vec<f64>,
    pub households: f64,
}

impl ZoneActivity {
    pub fn jobs_in(&self, sectors: &[u8]) -> f64 {
        sectors
            .iter()
            .map(|&k| {
                self.jobs_by_sector
                    .get(k as usize - 1)
                    .copied()
                    .unwrap_or(0.0)
            })
            .sum()
    }
}

/// Daily trip ends of a class at each zone.
pub fn generate(zones: &[ZoneActivity], class: TruckClass) -> Vec<f64> {
    let r = truck_rates(class);
    zones
        .iter()
        .map(|z| {
            let mut v = 0.0;
            for (k, (_, sectors)) in QRFM_GROUPS.iter().enumerate() {
                v += r[k] * z.jobs_in(sectors);
            }
            v + r[4] * z.households
        })
        .collect()
}

/// The production-constrained gravity model: `origins[i]` spread over
/// destinations by `weight[j] * friction(i, j)`. Returns an `n x m` table
/// (`origins.len()` rows, `weight.len()` columns), row-major. A row whose
/// destinations all have zero weight or friction keeps no trips, and its
/// origins are returned in the second value.
pub fn gravity(
    origins: &[f64],
    weight: &[f64],
    friction: &dyn Fn(usize, usize) -> f64,
) -> (Vec<f64>, f64) {
    let (n, m) = (origins.len(), weight.len());
    let mut t = vec![0.0; n * m];
    let mut lost = 0.0;
    for i in 0..n {
        if origins[i] <= 0.0 {
            continue;
        }
        let mut sum = 0.0;
        for j in 0..m {
            let f = friction(i, j);
            if weight[j] > 0.0 && f > 0.0 && f.is_finite() {
                let v = weight[j] * f;
                t[i * m + j] = v;
                sum += v;
            }
        }
        if sum > 0.0 {
            let k = origins[i] / sum;
            for v in &mut t[i * m..(i + 1) * m] {
                *v *= k;
            }
        } else {
            lost += origins[i];
        }
    }
    (t, lost)
}

/// `exp(c t)`, zero where there is no path.
pub fn exponential(c: f64, t: f64) -> f64 {
    if t.is_finite() { math::exp(c * t) } else { 0.0 }
}

/// `t^b exp(c t)` with `t` raised to `min_t`, zero where there is no path.
pub fn gamma(b: f64, c: f64, t: f64, min_t: f64) -> f64 {
    if !t.is_finite() {
        return 0.0;
    }
    let t = t.max(min_t);
    math::exp(b * math::ln(t) + c * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(jobs: &[(u8, f64)], households: f64) -> ZoneActivity {
        let mut v = vec![0.0; 20];
        for &(k, n) in jobs {
            v[k as usize - 1] = n;
        }
        ZoneActivity {
            jobs_by_sector: v,
            households,
        }
    }

    #[test]
    fn qrfm_groups_cover_every_sector_once() {
        let mut seen = [0; 20];
        for (_, s) in QRFM_GROUPS {
            for &k in s {
                seen[k as usize - 1] += 1;
            }
        }
        assert_eq!(seen, [1; 20]);
        let mut seen = [0; 20];
        for (_, s) in NCHRP_GROUPS {
            for &k in s {
                seen[k as usize - 1] += 1;
            }
        }
        assert_eq!(seen, [1; 20]);
    }

    #[test]
    fn trip_ends_are_rates_times_units() {
        // 10 construction jobs (CNS04), 20 retail (CNS07), 100 households.
        let z = zone(&[(4, 10.0), (7, 20.0)], 100.0);
        let su = generate(std::slice::from_ref(&z), TruckClass::SingleUnit)[0];
        assert!((su - (0.289 * 10.0 + 0.253 * 20.0 + 0.099 * 100.0)).abs() < 1e-12);
        let cu = generate(&[z], TruckClass::Combination)[0];
        assert!((cu - (0.174 * 10.0 + 0.065 * 20.0 + 0.038 * 100.0)).abs() < 1e-12);
    }

    #[test]
    fn gravity_keeps_origins_and_follows_friction() {
        // One origin of 100 trips; two destinations of equal weight, one 10
        // minutes away and one 20, exp(-0.1 t).
        let (t, lost) = gravity(&[100.0], &[1.0, 1.0], &|_, j| {
            exponential(-0.1, if j == 0 { 10.0 } else { 20.0 })
        });
        assert_eq!(lost, 0.0);
        assert!((t[0] + t[1] - 100.0).abs() < 1e-12);
        let e = std::f64::consts::E;
        assert!((t[0] / t[1] - e).abs() < 1e-9, "ratio exp(1): {t:?}");
        // No path anywhere: the trips are reported, not kept.
        let (t, lost) = gravity(&[5.0, 0.0], &[1.0], &|_, _| {
            exponential(-0.1, f64::INFINITY)
        });
        assert_eq!(t, vec![0.0, 0.0]);
        assert_eq!(lost, 5.0);
        // The gamma function: t^-1 e^0 at 4 minutes is a quarter; a time
        // under the floor is raised to it.
        assert!((gamma(-1.0, 0.0, 4.0, 1.0) - 0.25).abs() < 1e-12);
        assert!((gamma(-1.0, 0.0, 0.2, 1.0) - 1.0).abs() < 1e-12);
    }
}

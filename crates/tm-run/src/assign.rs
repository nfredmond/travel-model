//! Vehicle trips by period from the demand model's trip matrices, traffic
//! assignment for each period, volume averaging, and congested link times.
//!
//! **Which trips load the road network, and at what occupancy.** The pack's
//! trip-matrix spec (`write_trip_matrices.yaml` and
//! `write_trip_matrices_annotate_trips_preprocessor.csv`) already turns
//! person trips into vehicle trips: drive-alone trips count once, shared
//! ride 2 trips are divided by `OCC_SHARED2: 2.0`, and shared ride 3+ trips
//! by `OCC_SHARED3: 3.33`, each times the tour's participants. The run loads
//! three classes: drive alone (`DRIVEALONEFREE` plus `DRIVEALONEPAY`),
//! shared ride 2, and shared ride 3+, each at one passenger car equivalent.
//! Park-and-ride legs load separately in [`crate::drive_access`].
//! Walk, bicycle and transit passenger miles do not load roads. The spec writes no
//! matrix for taxi and ride-hail trips, so they do not load the network;
//! the run counts them.
//!
//! **Period capacity.** Each period's capacity is the hourly capacity times
//! the period's hours, MTC's own factors from Travel Model One's highway
//! assignment script (`model-files/scripts/assign/HwyAssign.job`, read
//! 2026-11-15: "set the capacity factor, which is the number of hours
//! represented in the assignment"): EA 3, AM 4, MD 5, PM 4, EV 8. The same
//! script's convergence targets are used: relative gap 0.0005 for AM, MD,
//! and PM and 0.003 for EA and EV. Its iteration caps (1,000 peak, 100
//! off-peak) are replaced by the run's cap. The method is this program's
//! choice, not the script's: the run uses biconjugate Frank-Wolfe, while the
//! script runs Cube's standard equilibrium assignment (line 184 reads
//! `parameters combine = equi; , enhance = 2`, and a semicolon starts a
//! comment in a Cube script, so `enhance = 2` is switched off). Both solve
//! for the same user equilibrium to the same gap.
//!
//! **What is averaged between iterations.** Link volumes, by the method of
//! successive averages over iterations of one kind (see [`crate::feedback`]):
//! after the n-th iteration in an average, the average is (1 - 1/n) times
//! the previous average plus 1/n times the new volumes. Congested times
//! come from the averaged volumes through each link's BPR curve, and the
//! next iteration's skims from those times. Travel Model One averages every
//! iteration with equal weight
//! (`model-files/scripts/feedback/AverageNetworkVolumes.job`, weights 1.0,
//! 0.5, 0.33 in `RunModel.bat`); the run starts the average over at its
//! first full-population iteration, so sampled iterations do not stay in
//! reported volumes. Averaging volumes rather than skims keeps times
//! consistent with a flow pattern on the network.

use serde::{Deserialize, Serialize};
use tm_abm::trips::matrices::TripMatrices;
use tm_roadnet::{
    Algorithm, CarSkims, LinkTimes, PeriodAssignment, PeriodAssignmentInput, RoadNetwork,
    VehicleClass, ZoneModel,
};

use crate::skims::PERIODS;

/// Hours of capacity per period (Travel Model One, `HwyAssign.job`).
pub const CAPACITY_HOURS: [f64; 5] = [3.0, 4.0, 5.0, 4.0, 8.0];

/// Relative gap targets per period (Travel Model One, `HwyAssign.job`).
pub const RELATIVE_GAP: [f64; 5] = [0.003, 0.0005, 0.0005, 0.0005, 0.003];

/// The vehicle classes, and the trip-matrix tables each sums.
pub const CLASSES: [(&str, [&str; 2]); 3] = [
    ("drive_alone", ["DRIVEALONEFREE", "DRIVEALONEPAY"]),
    ("shared_ride_2", ["SHARED2FREE", "SHARED2PAY"]),
    ("shared_ride_3", ["SHARED3FREE", "SHARED3PAY"]),
];

/// Vehicle trips for one period, by class, `zones x zones`.
pub fn vehicle_trips(
    m: &TripMatrices,
    period: &str,
    zones: usize,
) -> Result<Vec<VehicleClass>, String> {
    let file = m
        .files
        .iter()
        .find(|f| {
            f.matrices
                .iter()
                .any(|(n, _)| n.ends_with(&format!("_{period}")))
        })
        .ok_or_else(|| format!("no trip matrices for period {period}"))?;
    let want: Vec<i64> = (1..=zones as i64).collect();
    if file.zones != want {
        return Err(format!(
            "the {period} trip matrices have {} zones, not the run's 1 to {zones}",
            file.zones.len()
        ));
    }
    CLASSES
        .iter()
        .map(|(name, tables)| {
            let mut trips = vec![0.0; zones * zones];
            for t in tables {
                let key = format!("{t}_{period}");
                let v = file
                    .matrix(&key)
                    .ok_or_else(|| format!("no trip matrix {key}"))?;
                for (a, b) in trips.iter_mut().zip(v) {
                    *a += b;
                }
            }
            Ok(VehicleClass {
                name: (*name).to_string(),
                pce: 1.0,
                trips,
            })
        })
        .collect()
}

/// Assigns every period, `threads` at a time (0: one thread per period).
/// Periods are independent, so results do not depend on the thread count.
pub fn assign_periods(
    zm: &ZoneModel,
    demand: Vec<Vec<VehicleClass>>,
    max_iterations: usize,
    threads: usize,
) -> Result<Vec<PeriodAssignment>, String> {
    let inputs: Vec<PeriodAssignmentInput> = demand
        .into_iter()
        .enumerate()
        .map(|(p, classes)| {
            let mut i = PeriodAssignmentInput::new(PERIODS[p], classes, CAPACITY_HOURS[p]);
            i.algorithm = Algorithm::BiconjugateFrankWolfe;
            i.max_iterations = max_iterations;
            i.relative_gap = RELATIVE_GAP[p];
            i
        })
        .collect();
    let workers = if threads == 0 {
        inputs.len()
    } else {
        threads.min(inputs.len())
    };
    let mut out: Vec<Option<Result<PeriodAssignment, String>>> =
        (0..inputs.len()).map(|_| None).collect();
    if workers <= 1 {
        for (k, i) in inputs.iter().enumerate() {
            out[k] = Some(zm.assign(i).map_err(|e| e.to_string()));
        }
    } else {
        std::thread::scope(|sc| {
            let handles: Vec<_> = (0..workers)
                .map(|w| {
                    let inputs = &inputs;
                    sc.spawn(move || {
                        inputs
                            .iter()
                            .enumerate()
                            .filter(|(k, _)| k % workers == w)
                            .map(|(k, i)| (k, zm.assign(i).map_err(|e| e.to_string())))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for h in handles {
                for (k, r) in h.join().expect("assignment thread") {
                    out[k] = Some(r);
                }
            }
        });
    }
    out.into_iter()
        .map(|r| r.expect("every period assigned"))
        .collect()
}

/// Base assignment classes before optional park-and-ride road legs: the
/// resident classes ([`CLASSES`]), then [`crate::external::CLASSES`].
pub fn all_class_names() -> Vec<&'static str> {
    CLASSES
        .iter()
        .map(|c| c.0)
        .chain(crate::external::CLASSES.iter().map(|c| c.0))
        .collect()
}

/// Averaged link volumes for one period: vehicles by class and direction.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeriodVolumes {
    /// `[class][link]`, A to B.
    pub ab: Vec<Vec<f64>>,
    /// `[class][link]`, B to A (zero on one-way links).
    pub ba: Vec<Vec<f64>>,
    /// Passenger car equivalents of each class. Empty in runs made before
    /// trucks were modeled, where every class was one.
    #[serde(default)]
    pub pce: Vec<f64>,
}

impl PeriodVolumes {
    /// Vehicles A to B, every class.
    pub fn total_ab(&self, l: usize) -> f64 {
        self.ab.iter().map(|c| c[l]).sum()
    }
    /// Vehicles B to A, every class.
    pub fn total_ba(&self, l: usize) -> f64 {
        self.ba.iter().map(|c| c[l]).sum()
    }
    fn pce_of(&self, c: usize) -> f64 {
        self.pce.get(c).copied().unwrap_or(1.0)
    }
    /// Passenger car equivalents A to B, as the assignment loads them.
    pub fn pce_ab(&self, l: usize) -> f64 {
        self.ab
            .iter()
            .enumerate()
            .map(|(c, v)| v[l] * self.pce_of(c))
            .sum()
    }
    /// Passenger car equivalents B to A.
    pub fn pce_ba(&self, l: usize) -> f64 {
        self.ba
            .iter()
            .enumerate()
            .map(|(c, v)| v[l] * self.pce_of(c))
            .sum()
    }

    /// Volumes of an assignment, with the classes' passenger car
    /// equivalents.
    pub fn from_assignment(a: &PeriodAssignment, pce: &[f64]) -> Self {
        let nc = a.class_names.len();
        PeriodVolumes {
            ab: (0..nc)
                .map(|c| a.links.iter().map(|l| l.ab_by_class[c]).collect())
                .collect(),
            ba: (0..nc)
                .map(|c| a.links.iter().map(|l| l.ba_by_class[c]).collect())
                .collect(),
            pce: pce.to_vec(),
        }
    }

    /// `(1 - w) * self + w * new`.
    pub fn average_in(&mut self, new: &PeriodVolumes, w: f64) {
        for (a, b) in self
            .ab
            .iter_mut()
            .zip(&new.ab)
            .chain(self.ba.iter_mut().zip(&new.ba))
        {
            for (x, y) in a.iter_mut().zip(b) {
                *x = (1.0 - w) * *x + w * y;
            }
        }
    }
}

/// Congested link times for a period from its volumes, in passenger car
/// equivalents, through each link's volume-delay curve at the period's
/// capacity: `tm_roadnet::congested_link_times`, the curves the assignment
/// uses. On a network with the default curves that is `tm_net::vdf::bpr`
/// on every link, value for value what this function computed before MTC's
/// curves were an option (the `link_times_match_the_bpr_expressions` test);
/// with MTC's curves (see [`crate::options`]) Akcelik links use their own.
pub fn link_times(
    net: &RoadNetwork,
    vols: &PeriodVolumes,
    period: usize,
) -> Result<LinkTimes, String> {
    let n = net.car.links.len();
    let ab: Vec<f64> = (0..n).map(|l| vols.pce_ab(l)).collect();
    let ba: Vec<f64> = (0..n).map(|l| vols.pce_ba(l)).collect();
    tm_roadnet::congested_link_times(net, &ab, &ba, CAPACITY_HOURS[period])
        .map_err(|e| format!("congested link times, period {}: {e}", PERIODS[period]))
}

/// Every period's congested link times at `vols`, in period order.
pub fn period_link_times(
    net: &RoadNetwork,
    vols: &[PeriodVolumes],
) -> Result<Vec<LinkTimes>, String> {
    (0..PERIODS.len())
        .map(|p| link_times(net, &vols[p], p))
        .collect()
}

/// Sum of |new - old| over sum of |old|, in percent, across matrices.
/// Unchanged zeros give zero. A change from an all-zero base gives +infinity
/// because no finite relative change exists. Invalid measurements give NaN.
pub fn change_percent(old: &[&[f64]], new: &[&[f64]]) -> f64 {
    if old.len() != new.len() {
        return f64::NAN;
    }
    let (mut num, mut den) = (0.0, 0.0);
    for (o, n) in old.iter().zip(new) {
        if o.len() != n.len() {
            return f64::NAN;
        }
        for (a, b) in o.iter().zip(n.iter()) {
            num += (b - a).abs();
            den += a.abs();
        }
    }
    if !num.is_finite() || !den.is_finite() {
        return f64::NAN;
    }
    if den == 0.0 {
        return if num == 0.0 { 0.0 } else { f64::INFINITY };
    }
    let percent = 100.0 * num / den;
    if percent.is_finite() {
        percent
    } else {
        f64::NAN
    }
}

/// Every period's car skims at the given link times.
pub fn car_skims(zm: &ZoneModel, times: &[LinkTimes]) -> Result<Vec<CarSkims>, String> {
    times
        .iter()
        .map(|t| zm.car_skims(t).map_err(|e| e.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vehicle_classes_sum_free_and_pay_tables() {
        use tm_abm::trips::matrices::MatrixFile;
        let names = [
            "DRIVEALONEFREE",
            "DRIVEALONEPAY",
            "SHARED2FREE",
            "SHARED2PAY",
            "SHARED3FREE",
            "SHARED3PAY",
            "WALK",
        ];
        let m = TripMatrices {
            files: vec![MatrixFile {
                file_name: "trips_am.omx".into(),
                mapping_name: "zone_id".into(),
                zones: vec![1, 2],
                matrices: names
                    .iter()
                    .enumerate()
                    .map(|(k, n)| (format!("{n}_AM"), vec![k as f64 + 1.0; 4]))
                    .collect(),
            }],
        };
        let v = vehicle_trips(&m, "AM", 2).unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].trips, vec![3.0; 4], "drive alone free plus pay");
        assert_eq!(v[1].trips, vec![7.0; 4]);
        assert_eq!(
            v[2].trips,
            vec![11.0; 4],
            "walk trips do not load the network"
        );
        assert!(vehicle_trips(&m, "PM", 2).is_err());
        assert!(vehicle_trips(&m, "AM", 3).is_err(), "zones must be 1 to N");
    }

    #[test]
    fn averaging_is_successive() {
        let mut a = PeriodVolumes {
            ab: vec![vec![10.0]],
            ba: vec![vec![0.0]],
            pce: Vec::new(),
        };
        let b = PeriodVolumes {
            ab: vec![vec![40.0]],
            ba: vec![vec![6.0]],
            pce: Vec::new(),
        };
        a.average_in(&b, 0.5);
        assert_eq!(a.ab[0][0], 25.0);
        assert_eq!(a.ba[0][0], 3.0);
        assert_eq!(change_percent(&[&[10.0, 10.0]], &[&[11.0, 9.0]]), 10.0);
    }
}

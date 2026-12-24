//! Commuting across the region's edge, from LODES origin-destination flows.
//!
//! **Splitting the flows.** Every LODES flow (S000, primary jobs) with an
//! end in the region falls in one of three groups: home and work in the
//! region; home in the region and work outside it (the region's own states'
//! `main` files, and the other states' `aux` files that
//! `tm_data::lodes_external` reads); and home outside, work in the region
//! (the region's own states' `main` and `aux` files). Home and workplace
//! blocks map to zones by their block group; an outside end maps to its
//! county.
//!
//! **Residents who work outside.** For each home zone the run takes the
//! LODES share of its residents' primary jobs that lie outside the region,
//! by county. The resident demand model still places every worker inside
//! the region; the feedback loop takes that share of each zone's work-tour
//! travel out of the road loading (see [`super::work_tour_removal`]), and
//! these commuting trips carry the same workers to the boundary instead.
//! The share applies to the model's own workers (from the ACS), so what is
//! taken out and what is put back are the same people.
//!
//! **Workers who live outside.** LODES counts of jobs in each zone held by
//! people who live outside, by home county, as published.
//!
//! **Daily vehicle trips.** Each commuter makes
//! `COMMUTE_TRIPS_PER_DAY x SHARE_WORKING_ON_A_WEEKDAY x (1 - work-from-home
//! share) x auto share / WORK_TRIP_OCCUPANCY` vehicle trips a day, half each
//! way, with the work-from-home and auto shares from the region's ACS table
//! B08301 (see [`CommuteFactors`]).
//!
//! **Which station.** Each (zone, county) flow is split across the stations
//! by a logit on route time ([`station_shares`]): the free-flow drive
//! between the zone and the station, plus a straight line from the station
//! to the county's internal point (Census Gazetteer) at
//! [`super::factors::outside_speed_mph`]. The dispersion is
//! [`super::factors::station_choice_dispersion_per_min`]. A flow that took
//! only its fastest station put 26,368 more daily trips on I-89 than its
//! counts in Chittenden County, VT (decision 126).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tm_data::lodes::{JobType, LodesOptions, LodesRegion};
use tm_data::lodes_external::{LodesOutbound, OutboundState};
use tm_data::region::Region;
use tm_roadnet::LonLat;
use tm_roadnet::geom::haversine_m;

use super::factors::{
    COMMUTE_TRIPS_PER_DAY, SHARE_WORKING_ON_A_WEEKDAY, WORK_TRIP_OCCUPANCY, outside_speed_mph,
    station_choice_dispersion_per_min,
};
use super::stations::Station;

/// Study year and auxiliary file coverage used to size boundary demand.
/// Earlier workplace files supplement OD weights. Their jobs never enter
/// a comparison against the study year's residence counts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommuteBasis {
    pub job_type: JobType,
    pub study_year: u16,
    pub outbound_read: bool,
    pub earlier_states: Vec<OutboundState>,
    pub missing_states: Vec<String>,
}

/// LODES flows with an end in the region, by zone and outside county.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LodesSplit {
    /// Older saved runs did not record this breakdown.
    #[serde(default)]
    pub basis: Option<CommuteBasis>,
    /// Per zone: residents' primary jobs inside the region.
    pub live_and_work_inside: Vec<f64>,
    /// Per zone: residents' primary jobs outside, by county GEOID.
    pub work_outside: Vec<BTreeMap<String, f64>>,
    /// Per zone: jobs held by people who live outside, by home county.
    pub live_outside: Vec<BTreeMap<String, f64>>,
    /// Jobs whose region end lies in no zone (a water-only block group).
    pub unzoned: f64,
}

/// Primary jobs with exactly one end inside, before conversion to daily trips.
/// Only the workplace file determines a job's year. Missing workplace data for
/// another state do not erase inbound jobs recorded in the study states.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutsideCounty {
    pub geoid: String,
    pub name: Option<String>,
    pub resident_jobs_there: Option<f64>,
    pub workplace_year: Option<u16>,
    pub local_jobs_held_by_their_residents: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutsideCounties {
    pub gazetteer_year: Option<u16>,
    pub rows: Vec<OutsideCounty>,
}

impl LodesSplit {
    /// Share of a zone's residents' primary jobs that lie outside the
    /// region (0 for a zone with no LODES residents).
    pub fn out_share(&self, zone: usize) -> f64 {
        let out: f64 = self.work_outside[zone].values().sum();
        let all = out + self.live_and_work_inside[zone];
        if all > 0.0 { out / all } else { 0.0 }
    }
    pub fn total_out(&self) -> f64 {
        self.work_outside.iter().flat_map(|m| m.values()).sum()
    }
    pub fn total_in(&self) -> f64 {
        self.live_outside.iter().flat_map(|m| m.values()).sum()
    }

    /// Keep the county identity from LODES, even when the Gazetteer has
    /// retired it. Do not rank a one-sided record as a small two-way flow.
    pub(super) fn outside_counties(
        &self,
        names: Option<&tm_data::region::CountyList>,
    ) -> Option<OutsideCounties> {
        let basis = self.basis.as_ref().filter(|b| b.outbound_read)?;
        let mut totals: BTreeMap<&str, [f64; 2]> = BTreeMap::new();
        for (direction, zones) in [&self.work_outside, &self.live_outside]
            .into_iter()
            .enumerate()
        {
            for (id, jobs) in zones.iter().flatten() {
                totals.entry(id).or_default()[direction] += jobs;
            }
        }
        let mut rows = Vec::new();
        for (id, [outgoing, incoming]) in totals {
            if outgoing == 0.0 && incoming == 0.0 {
                continue;
            }
            if id.len() != 5 || !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // A local workplace file can include a home outside the list of
            // jurisdictions we can query for the opposite direction.
            let workplace_year = tm_data::region::StateFips::new(&id[..2])
                .ok()
                .filter(|state| !basis.missing_states.iter().any(|s| s == state.usps()))
                .and_then(|state| {
                    basis
                        .earlier_states
                        .iter()
                        .find(|s| s.usps == state.usps())
                        .map_or(Some(basis.study_year), |s| s.year)
                });
            if workplace_year.is_none() && outgoing != 0. {
                return None;
            }
            rows.push(OutsideCounty {
                geoid: id.to_owned(),
                name: names
                    .and_then(|list| list.find(id))
                    .map(|c| format!("{}, {}", c.name, c.usps)),
                resident_jobs_there: workplace_year.map(|_| outgoing),
                workplace_year,
                local_jobs_held_by_their_residents: incoming,
            });
        }
        // The map starts in GEOID order. A stable sort keeps that order for
        // ties and for incomplete records at the end.
        let both = |r: &OutsideCounty| {
            r.resident_jobs_there
                .map(|n| n + r.local_jobs_held_by_their_residents)
        };
        rows.sort_by(|a, b| match (both(a), both(b)) {
            (Some(x), Some(y)) => y.total_cmp(&x),
            (x, y) => y.is_some().cmp(&x.is_some()),
        });
        Some(OutsideCounties {
            gazetteer_year: names.map(|n| n.year),
            rows,
        })
    }
}

/// Splits LODES flows. `zone_of_bg` maps a 12-digit block group GEOID to a
/// zone index.
pub fn split_lodes(
    region: &Region,
    lodes: &LodesRegion,
    outbound: Option<&LodesOutbound>,
    zone_of_bg: &BTreeMap<String, usize>,
) -> Result<LodesSplit, String> {
    let (job_type, study_year) = lodes.commuting_basis().map_err(|e| e.to_string())?;
    if job_type != LodesOptions::commuting().job_type {
        return Err(format!(
            "Boundary demand needs primary jobs (JT01). The flow table contains {}.",
            job_type.code()
        ));
    }
    if let Some(o) = outbound {
        o.validate_for(job_type, study_year)
            .map_err(|e| e.to_string())?;
    }
    let z = zone_of_bg.values().max().map_or(0, |m| m + 1);
    let mut s = LodesSplit {
        basis: Some(CommuteBasis {
            job_type,
            study_year,
            outbound_read: outbound.is_some(),
            earlier_states: outbound
                .into_iter()
                .flat_map(LodesOutbound::earlier_years)
                .cloned()
                .collect(),
            missing_states: outbound
                .into_iter()
                .flat_map(LodesOutbound::missing)
                .map(|s| s.usps.clone())
                .collect(),
        }),
        live_and_work_inside: vec![0.0; z],
        work_outside: vec![BTreeMap::new(); z],
        live_outside: vec![BTreeMap::new(); z],
        unzoned: 0.0,
    };
    let zone = |g: &str| g.get(..12).and_then(|bg| zone_of_bg.get(bg).copied());
    let county = |g: &str| g.get(..5).unwrap_or("").to_string();
    let mut add = |h: &str, w: &str, v: f64| {
        let (hi, wi) = (region.contains_geoid(h), region.contains_geoid(w));
        match (hi, wi) {
            (true, true) => match zone(h) {
                Some(k) => s.live_and_work_inside[k] += v,
                None => s.unzoned += v,
            },
            (true, false) => match zone(h) {
                Some(k) => *s.work_outside[k].entry(county(w)).or_default() += v,
                None => s.unzoned += v,
            },
            (false, true) => match zone(w) {
                Some(k) => *s.live_outside[k].entry(county(h)).or_default() += v,
                None => s.unzoned += v,
            },
            (false, false) => {}
        }
    };
    for st in &lodes.states {
        let i = st
            .od
            .column("S000")
            .ok_or_else(|| format!("LODES {} flows lack S000", st.state.name()))?;
        // A cross-state job can have both ends within a multi-state region.
        // Classify each end by county regardless of the main or aux label.
        for f in &st.od.flows {
            add(&f.h_geocode, &f.w_geocode, f.values[i] as f64);
        }
    }
    if let Some(o) = outbound
        && !o.flows.flows.is_empty()
    {
        let i = o
            .flows
            .column("S000")
            .ok_or("LODES outbound flows lack S000")?;
        for f in &o.flows.flows {
            add(&f.h_geocode, &f.w_geocode, f.values[i] as f64);
        }
    }
    Ok(s)
}

/// The factors that turn commuters into daily vehicle trips.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommuteFactors {
    pub share_working_on_a_weekday: f64,
    /// ACS B08301: workers who worked from home, over all workers.
    pub work_from_home_share: f64,
    /// ACS B08301: car, truck, or van, over workers who did not work from
    /// home.
    pub auto_share: f64,
    pub occupancy: f64,
    pub trips_per_day: f64,
    /// Where the two ACS shares came from, or why they were not available.
    pub acs_source: String,
}

impl CommuteFactors {
    /// From ACS B08301 totals for the region: all workers, car, truck, or
    /// van, and worked from home.
    pub fn new(total: f64, auto: f64, home: f64, acs_source: String) -> CommuteFactors {
        let wfh = if total > 0.0 { home / total } else { 0.0 };
        let travel = total - home;
        CommuteFactors {
            share_working_on_a_weekday: SHARE_WORKING_ON_A_WEEKDAY,
            work_from_home_share: wfh,
            auto_share: if travel > 0.0 { auto / travel } else { 1.0 },
            occupancy: WORK_TRIP_OCCUPANCY,
            trips_per_day: COMMUTE_TRIPS_PER_DAY,
            acs_source,
        }
    }

    /// Vehicle trips a day, both ways together, per commuter.
    pub fn vehicle_trips_per_worker(&self) -> f64 {
        self.trips_per_day
            * self.share_working_on_a_weekday
            * (1.0 - self.work_from_home_share)
            * self.auto_share
            / self.occupancy
    }
}

/// Commuters between one zone and one station.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommuteFlow {
    /// Zone index (0-based).
    pub zone: usize,
    /// Station index (0-based).
    pub station: usize,
    /// True for residents who work outside; false for workers who live
    /// outside.
    pub residents: bool,
    pub workers: f64,
    /// Daily vehicle trips each way (to work, and back).
    pub vehicle_trips_each_way: f64,
}

/// Commuting routed to stations.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CommuteTrips {
    pub flows: Vec<CommuteFlow>,
    /// Workers no station could carry (no station, or no path), by group.
    pub unrouted_residents: f64,
    pub unrouted_inbound: f64,
    /// Outside counties with no internal point (their state's mean point
    /// stood in), and counties with neither.
    pub counties_by_state_point: Vec<String>,
    pub counties_unplaced: Vec<String>,
}

/// County internal points with a fallback to the mean of the state's
/// counties.
pub struct CountyPoints {
    pub points: BTreeMap<String, LonLat>,
    pub states: BTreeMap<String, LonLat>,
}

impl CountyPoints {
    pub fn new(points: BTreeMap<String, LonLat>) -> CountyPoints {
        let mut acc: BTreeMap<String, (f64, f64, f64)> = BTreeMap::new();
        for (g, p) in &points {
            let e = acc.entry(g[..2].to_string()).or_default();
            e.0 += p.lon;
            e.1 += p.lat;
            e.2 += 1.0;
        }
        let states = acc
            .into_iter()
            .map(|(k, (x, y, n))| {
                (
                    k,
                    LonLat {
                        lon: x / n,
                        lat: y / n,
                    },
                )
            })
            .collect();
        CountyPoints { points, states }
    }

    /// The county's point, and whether it is the state's mean instead.
    pub fn get(&self, county: &str) -> Option<(LonLat, bool)> {
        if let Some(p) = self.points.get(county) {
            return Some((*p, false));
        }
        county
            .get(..2)
            .and_then(|s| self.states.get(s))
            .map(|p| (*p, true))
    }
}

/// Each station's route time for a flow between zone `z` and a county:
/// `time(s)` is the drive between the zone and station `s` in the flow's
/// direction (infinite with no path), plus the straight line from the
/// station to the county's point. `None` where there is no path.
pub fn station_times(
    stations: &[Station],
    county: LonLat,
    time: &dyn Fn(usize) -> f64,
) -> Vec<Option<f64>> {
    stations
        .iter()
        .enumerate()
        .map(|(s, st)| {
            let t = time(s);
            if !t.is_finite() {
                return None;
            }
            let outside =
                haversine_m(st.location, county) / 1609.344 / outside_speed_mph(st.class) * 60.0;
            Some(t + outside)
        })
        .collect()
}

/// Shares of a flow by station: a multinomial logit on route time,
/// `exp(-theta (t_s - t_min)) / sum`, over the stations with a path, in
/// station order. Measuring from the least time keeps every term at most 1.
/// Empty when no station has a path.
pub fn station_shares(times: &[Option<f64>], theta: f64) -> Vec<(usize, f64)> {
    let least = times
        .iter()
        .flatten()
        .copied()
        .fold(f64::INFINITY, f64::min);
    if !least.is_finite() {
        return Vec::new();
    }
    let w: Vec<(usize, f64)> = times
        .iter()
        .enumerate()
        .filter_map(|(s, t)| t.map(|t| (s, tm_core::math::exp(-theta * (t - least)))))
        .collect();
    let total: f64 = w.iter().map(|x| x.1).sum();
    w.into_iter().map(|(s, x)| (s, x / total)).collect()
}

/// Routes commuters to stations. `workers[z]` is the model's employed
/// residents of zone `z`; `skim(o, d)` the free-flow drive time between
/// assignment zones (zones `0..Z`, then stations).
pub fn route(
    split: &LodesSplit,
    workers: &[f64],
    stations: &[Station],
    points: &CountyPoints,
    factors: &CommuteFactors,
    skim: &dyn Fn(usize, usize) -> f64,
) -> CommuteTrips {
    let z = split.live_and_work_inside.len();
    let per = factors.vehicle_trips_per_worker() / 2.0;
    let theta = station_choice_dispersion_per_min();
    let mut out = CommuteTrips::default();
    let mut acc: BTreeMap<(usize, usize, bool), f64> = BTreeMap::new();
    let mut by_state = std::collections::BTreeSet::new();
    let mut unplaced = std::collections::BTreeSet::new();
    for zone in 0..z {
        let out_total: f64 = split.work_outside[zone].values().sum();
        let share = split.out_share(zone);
        for (residents, flows) in [
            (true, &split.work_outside[zone]),
            (false, &split.live_outside[zone]),
        ] {
            for (county, &jobs) in flows {
                // Residents: the model's workers times the LODES share of
                // this zone's residents who work in this county.
                let w = if residents {
                    if out_total > 0.0 {
                        workers[zone] * share * jobs / out_total
                    } else {
                        0.0
                    }
                } else {
                    jobs
                };
                if w <= 0.0 {
                    continue;
                }
                let Some((p, state_point)) = points.get(county) else {
                    unplaced.insert(county.clone());
                    if residents {
                        out.unrouted_residents += w;
                    } else {
                        out.unrouted_inbound += w;
                    }
                    continue;
                };
                if state_point {
                    by_state.insert(county.clone());
                }
                let t = |s: usize| {
                    // The choice uses travel time to work, but loads a
                    // round trip. A station must also allow the return.
                    let (o, d) = if residents {
                        (zone, z + s)
                    } else {
                        (z + s, zone)
                    };
                    if skim(d, o).is_finite() {
                        skim(o, d)
                    } else {
                        f64::INFINITY
                    }
                };
                let shares = station_shares(&station_times(stations, p, &t), theta);
                if !shares.is_empty() {
                    for (s, sh) in shares {
                        *acc.entry((zone, s, residents)).or_default() += w * sh;
                    }
                } else if residents {
                    out.unrouted_residents += w;
                } else {
                    out.unrouted_inbound += w;
                }
            }
        }
    }
    out.flows = acc
        .into_iter()
        .map(|((zone, station, residents), workers)| CommuteFlow {
            zone,
            station,
            residents,
            workers,
            vehicle_trips_each_way: workers * per,
        })
        .collect();
    out.counties_by_state_point = by_state.into_iter().collect();
    out.counties_unplaced = unplaced.into_iter().collect();
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::external::factors::StationClass;
    use tm_data::lodes::OdPart;
    use tm_data::lodes::{Crosswalk, LodesState, LodesTable, OdFlow, OdTable};
    use tm_data::region::{CountyFips, StateFips};

    fn table() -> LodesTable {
        LodesTable {
            geocode_column: String::new(),
            columns: Vec::new(),
            rows: Vec::new(),
            create_dates: Vec::new(),
        }
    }

    fn flow(w: &str, h: &str, part: OdPart, v: i64) -> OdFlow {
        OdFlow {
            w_geocode: w.into(),
            h_geocode: h.into(),
            part,
            values: vec![v],
        }
    }

    /// Zone 0 is block group 500070001001, zone 1 is 500070002001; county
    /// 50011 is next door, 33009 is in New Hampshire.
    pub(crate) fn sample() -> (Region, LodesRegion, LodesOutbound, BTreeMap<String, usize>) {
        let region = Region::new("Test", [CountyFips::new("50", "007").unwrap()]).unwrap();
        let od = OdTable {
            columns: vec!["S000".into()],
            flows: vec![
                // Inside to inside.
                flow("500070002001001", "500070001001001", OdPart::Main, 30),
                // Resident of zone 0 working next door.
                flow("500110001001001", "500070001001001", OdPart::Main, 10),
                // Next-door resident working in zone 1.
                flow("500070002001002", "500110001001001", OdPart::Main, 7),
                // New Hampshire resident working in zone 1 (aux).
                flow("500070002001002", "330090001001001", OdPart::Aux, 3),
                // Outside to outside: ignored.
                flow("500110001001001", "500110001001002", OdPart::Main, 99),
                // A home in a water-only block group.
                flow("500110001001001", "500079999001001", OdPart::Main, 2),
            ],
        };
        let st = LodesState {
            state: StateFips::new("50").unwrap(),
            year: 2024,
            job_type: tm_data::lodes::LodesOptions::commuting().job_type,
            release_format: String::new(),
            data_vintage: String::new(),
            wac_blocks: table(),
            wac_block_groups: table(),
            rac_blocks: table(),
            rac_block_groups: table(),
            od,
            crosswalk: Crosswalk {
                columns: Vec::new(),
                rows: Vec::new(),
            },
        };
        let lodes = LodesRegion { states: vec![st] };
        let outbound = LodesOutbound {
            year: 2024,
            job_type: tm_data::lodes::LodesOptions::commuting().job_type,
            states: Vec::new(),
            flows: OdTable {
                columns: vec!["S000".into()],
                flows: vec![flow("330090001001001", "500070001001001", OdPart::Aux, 10)],
            },
        };
        let zones = BTreeMap::from([
            ("500070001001".to_string(), 0),
            ("500070002001".to_string(), 1),
        ]);
        (region, lodes, outbound, zones)
    }

    #[test]
    fn lodes_flows_split_by_which_end_is_inside() {
        let (region, lodes, outbound, zones) = sample();
        let s = split_lodes(&region, &lodes, Some(&outbound), &zones).unwrap();
        assert_eq!(s.live_and_work_inside, vec![30.0, 0.0]);
        assert_eq!(
            s.work_outside[0],
            BTreeMap::from([("33009".to_string(), 10.0), ("50011".to_string(), 10.0)])
        );
        assert_eq!(
            s.live_outside[1],
            BTreeMap::from([("33009".to_string(), 3.0), ("50011".to_string(), 7.0)])
        );
        assert_eq!(s.unzoned, 2.0);
        // 20 of zone 0's 50 resident jobs are outside.
        assert!((s.out_share(0) - 0.4).abs() < 1e-15);
        assert_eq!(s.out_share(1), 0.0);
        // Without the other states' files, New Hampshire jobs are missing.
        let s2 = split_lodes(&region, &lodes, None, &zones).unwrap();
        assert!((s2.out_share(0) - 0.25).abs() < 1e-15);
    }

    #[test]
    fn outside_counties_keep_directions_vintages_and_missing_data_separate() {
        let (region, lodes, outbound, zones) = sample();
        let mut split = split_lodes(&region, &lodes, Some(&outbound), &zones).unwrap();
        let names = tm_data::region::CountyList {
            year: 2026,
            counties: tm_data::region::parse_gazetteer_counties(
                "USPS|GEOID|NAME|ALAND|AWATER|INTPTLAT|INTPTLONG\nVT|50011|Franklin County|100|2|44|-73\n",
            ).unwrap(),
        };
        // A second zone adds 4 jobs, creating a tie broken by county code.
        split.work_outside[1].insert("33009".into(), 4.0);
        split.work_outside[1].insert("06001".into(), 18.0);
        split.work_outside[1].insert("06003".into(), 0.0);
        split.live_outside[1].insert("72001".into(), 90.0);
        split.live_outside[1].insert("50013".into(), 1.0);
        let basis = split.basis.as_mut().unwrap();
        basis.missing_states.push("PR".into());
        basis.earlier_states.push(OutboundState {
            usps: "NH".into(),
            year: Some(2022),
            jobs_from_region: 14,
        });
        let report = split.outside_counties(Some(&names)).unwrap();
        assert_eq!(report.gazetteer_year, Some(2026));
        let r = &report.rows;
        assert_eq!(
            r.iter().map(|row| row.geoid.as_str()).collect::<Vec<_>>(),
            ["06001", "33009", "50011", "50013", "72001"]
        );
        assert_eq!(r[1].workplace_year, Some(2022));
        assert_eq!(r[1].resident_jobs_there, Some(14.0));
        assert_eq!(r[1].local_jobs_held_by_their_residents, 3.0);
        assert_eq!(r[1].name, None);
        assert_eq!(r[2].workplace_year, Some(2024));
        assert_eq!(r[2].name.as_deref(), Some("Franklin County, VT"));
        assert_eq!(r[3].resident_jobs_there, Some(0.0));
        assert_eq!(r[4].resident_jobs_there, None);
        assert_eq!(r[4].workplace_year, None);
        assert_eq!(r[4].local_jobs_held_by_their_residents, 90.0);
        assert_eq!(
            r.iter()
                .filter_map(|row| row.resident_jobs_there)
                .sum::<f64>(),
            split.total_out()
        );
        assert_eq!(
            r.iter()
                .map(|row| row.local_jobs_held_by_their_residents)
                .sum::<f64>(),
            split.total_in()
        );
        let no_names = split.outside_counties(None).unwrap();
        assert_eq!(no_names.rows.len(), r.len());
        assert_eq!(no_names.gazetteer_year, None);
        assert!(no_names.rows.iter().all(|row| row.name.is_none()));
        let absent = split_lodes(&region, &lodes, None, &zones).unwrap();
        assert!(absent.outside_counties(Some(&names)).is_none());
        assert!(LodesSplit::default().outside_counties(None).is_none());
    }

    #[test]
    fn unlisted_home_state_keeps_inbound_jobs_without_guessing_outbound_jobs() {
        let (region, lodes, outbound, zones) = sample();
        let mut split = split_lodes(&region, &lodes, Some(&outbound), &zones).unwrap();
        split.live_outside[0].insert("78030".into(), 4.);
        let rows = split.outside_counties(None).unwrap().rows;
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].geoid, "78030");
        assert_eq!(rows[2].local_jobs_held_by_their_residents, 4.);
        assert_eq!(rows[2].resident_jobs_there, None);
        assert_eq!(rows[2].workplace_year, None);
        split.work_outside[1].insert("78030".into(), 1.);
        assert!(split.outside_counties(None).is_none());
        split.work_outside[1].remove("78030");
        split.live_outside[0].insert("78ABC".into(), 1.);
        assert!(split.outside_counties(None).is_none());
    }

    #[test]
    fn older_auxiliary_states_are_explicit_and_never_change_the_study_year() {
        let (region, mut lodes, mut outbound, zones) = sample();
        outbound.states = vec![
            OutboundState {
                usps: "NH".into(),
                year: Some(2024),
                jobs_from_region: 10,
            },
            OutboundState {
                usps: "MI".into(),
                year: Some(2021),
                jobs_from_region: 4,
            },
            OutboundState {
                usps: "PR".into(),
                year: None,
                jobs_from_region: 0,
            },
        ];
        outbound
            .flows
            .flows
            .push(flow("260010001001001", "500070001001001", OdPart::Aux, 4));
        let split = split_lodes(&region, &lodes, Some(&outbound), &zones).unwrap();
        let basis = split.basis.as_ref().unwrap();
        assert_eq!(basis.study_year, 2024);
        assert_eq!(basis.job_type, JobType::JT01);
        assert_eq!(basis.earlier_states, [outbound.states[1].clone()]);
        assert_eq!(basis.missing_states, ["PR"]);
        assert_eq!(split.out_share(0), 24.0 / 54.0);
        assert_eq!(outbound.jobs_same_year(), 10);
        assert_eq!(split.total_out(), 24.0);
        assert!(
            !split_lodes(&region, &lodes, None, &zones)
                .unwrap()
                .basis
                .unwrap()
                .outbound_read
        );

        outbound.year = 2023;
        assert!(
            split_lodes(&region, &lodes, Some(&outbound), &zones)
                .unwrap_err()
                .contains("2023")
        );
        outbound.year = 2024;
        outbound.job_type = JobType::JT00;
        assert!(
            split_lodes(&region, &lodes, Some(&outbound), &zones)
                .unwrap_err()
                .contains("JT00")
        );
        lodes.states[0].job_type = JobType::JT00;
        assert!(
            split_lodes(&region, &lodes, None, &zones)
                .unwrap_err()
                .contains("JT01")
        );
    }

    #[test]
    fn station_shares_follow_the_logit_and_skip_stations_without_a_path() {
        let theta = station_choice_dispersion_per_min();
        // 2 x 0.0134 / (0.72 x 0.35) per minute.
        assert!((theta - 0.106_349_206_349_206_35).abs() < 1e-15, "{theta}");
        // Equal times split evenly.
        let s = station_shares(&[Some(20.0), Some(20.0)], theta);
        assert_eq!(s, vec![(0, 0.5), (1, 0.5)]);
        // Ten minutes longer: odds of exp(-10 theta), about 0.345.
        let s = station_shares(&[Some(30.0), None, Some(20.0)], theta);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].0, s[1].0), (0, 2));
        let odds = s[0].1 / s[1].1;
        assert!((odds - (-10.0 * theta).exp()).abs() < 1e-12, "{odds}");
        assert!((s[0].1 + s[1].1 - 1.0).abs() < 1e-15);
        // No path anywhere: nothing.
        assert!(station_shares(&[None, None], theta).is_empty());
    }

    #[test]
    fn commuters_become_vehicle_trips_by_the_stated_factors() {
        // 1,000 workers, 100 from home, 800 by car.
        let f = CommuteFactors::new(1000.0, 800.0, 100.0, String::new());
        assert!((f.work_from_home_share - 0.1).abs() < 1e-15);
        assert!((f.auto_share - 800.0 / 900.0).abs() < 1e-15);
        let expect = 2.0 * 0.80 * 0.9 * (800.0 / 900.0) / 1.10;
        assert!((f.vehicle_trips_per_worker() - expect).abs() < 1e-15);
    }

    fn station(id: i64, lon: f64, class: StationClass) -> Station {
        Station {
            id,
            road: format!("road {id}"),
            side: "east".into(),
            class,
            class_from: String::new(),
            location: LonLat { lon, lat: 44.5 },
            links: Vec::new(),
            nodes: Vec::new(),
            offset_m: (0.0, 0.0),
            count: None,
            aadt: 0.0,
            single_unit: 0.0,
            combination: 0.0,
            volume_source: String::new(),
            road_key: None,
            heading: (0.0, 0.0),
            from_outside_stretch: false,
            both_ends: false,
        }
    }

    #[test]
    fn each_flow_splits_across_stations_by_a_logit_on_route_time() {
        let (region, lodes, outbound, zones) = sample();
        let split = split_lodes(&region, &lodes, Some(&outbound), &zones).unwrap();
        // Station 0 to the west, station 1 to the east, both freeways.
        let stations = vec![
            station(3, -73.5, StationClass::Freeway),
            station(4, -72.5, StationClass::Freeway),
        ];
        let west = LonLat {
            lon: -73.8,
            lat: 44.5,
        };
        let east = LonLat {
            lon: -72.0,
            lat: 44.5,
        };
        let points = CountyPoints::new(BTreeMap::from([
            // 50011 to the west, 33009 to the east.
            ("50011".to_string(), west),
            ("33009".to_string(), east),
        ]));
        let f = CommuteFactors::new(1000.0, 900.0, 100.0, String::new());
        // Ten minutes from either zone to either station.
        let skim = |_o: usize, _d: usize| 10.0;
        let workers = vec![60.0, 10.0];
        let r = route(&split, &workers, &stations, &points, &f, &skim);
        let get = |zone, station, residents| {
            r.flows
                .iter()
                .find(|x| x.zone == zone && x.station == station && x.residents == residents)
                .map(|x| x.workers)
                .unwrap_or(0.0)
        };
        // The share the logit gives the station nearer a county.
        let theta = station_choice_dispersion_per_min();
        let near_share = |county: LonLat| {
            let t = station_times(&stations, county, &|_| 10.0);
            let (a, b) = (t[0].unwrap(), t[1].unwrap());
            let (near, far) = if a < b { (a, b) } else { (b, a) };
            1.0 / (1.0 + (-theta * (far - near)).exp())
        };
        let (pw, pe) = (near_share(west), near_share(east));
        assert!(pw > 0.99 && pw < 1.0, "{pw}");
        // Zone 0: 60 model workers x 0.4 outside, 12 to each county; the
        // west county's 12 mostly by the west station, and the reverse.
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(get(0, 0, true), 12.0 * pw + 12.0 * (1.0 - pe)));
        assert!(close(get(0, 1, true), 12.0 * (1.0 - pw) + 12.0 * pe));
        assert!(close(get(1, 0, false), 7.0 * pw + 3.0 * (1.0 - pe)));
        assert!(close(get(1, 1, false), 7.0 * (1.0 - pw) + 3.0 * pe));
        // Nobody is lost in the split.
        let total: f64 = r.flows.iter().map(|x| x.workers).sum();
        assert!(close(total, 34.0), "{total}");
        assert_eq!(r.flows.len(), 4);
        let per = f.vehicle_trips_per_worker() / 2.0;
        assert!(
            r.flows
                .iter()
                .all(|x| (x.vehicle_trips_each_way - x.workers * per).abs() < 1e-12)
        );
        // With no path to the east station, everyone uses the west one.
        let skim2 = |o: usize, d: usize| {
            if o == 3 || d == 3 {
                f64::INFINITY
            } else {
                10.0
            }
        };
        let r2 = route(&split, &workers, &stations, &points, &f, &skim2);
        assert!(r2.flows.iter().all(|x| x.station == 0));
        assert_eq!(r2.unrouted_residents, 0.0);
        // The east station permits travel to work but no trip back for
        // both outward and inward workers. Every commuter uses the west.
        let one_way = |o: usize, d: usize| match (o, d) {
            (3, 0) | (1, 3) => f64::INFINITY,
            _ => 10.,
        };
        let r4 = route(&split, &workers, &stations, &points, &f, &one_way);
        assert_eq!(r4, r2);
        // With no station at all, the workers are counted as unrouted.
        let r3 = route(&split, &workers, &[], &points, &f, &skim);
        assert!(r3.flows.is_empty());
        assert!((r3.unrouted_residents - 24.0).abs() < 1e-12);
        assert!((r3.unrouted_inbound - 10.0).abs() < 1e-12);
    }
}

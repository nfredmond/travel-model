//! Sets up external and truck travel for a run, once, after zones are
//! connected: stations, their volumes, through trips, commuting, and truck
//! generation, with a notice for every factor and every gap. A dataset the
//! cache lacks leaves its piece out, says so, and does not stop the run.

use std::collections::BTreeMap;
use std::path::Path;

use tm_check::traffic::{MatchOptions, links_from_roadnet, match_sections};
use tm_data::YearChoice;
use tm_roadnet::{
    LonLat, StationGate, StationInput, ZoneModel, connect_zones_with_terminal_stations,
};

use super::commute::{self, CommuteFactors, CountyPoints};
use super::factors::{
    self, ATUS_2024, FHWA_VVD_1997, NCHRP_716, QRFM_3, THROUGH_MIN_ANGLE_DEG, TMIP_COMMERCIAL,
    TruckClass,
};
use super::stations::{self, Station};
use super::trucks::{self, NCHRP_GROUPS, ZoneActivity};
use super::{ExternalSetup, split_stations, usable_links};
use super::{corridor, through};
use crate::context::RunContext;
use crate::regionbuild::{CONNECTORS, RegionState, zone_inputs};
use crate::{Result, RunError, Stage};

fn station_inputs(stations: &[Station]) -> Vec<StationInput> {
    stations
        .iter()
        .map(|s| StationInput {
            id: s.id,
            location: s.location,
            nodes: s.nodes.clone(),
        })
        .collect()
}

/// Direct both ends of an external trip across the station's own
/// physical links where the network identifies both directions.
fn connect_stations(st: &RegionState, stations: &[Station]) -> Result<(ZoneModel, Vec<i64>)> {
    let net = st.network();
    let inputs = station_inputs(stations);
    let gates: Vec<_> = inputs
        .iter()
        .zip(stations)
        .filter_map(|(input, s)| StationGate::from_crossings(net, input, &s.links).ok())
        .collect();
    let model = connect_zones_with_terminal_stations(
        net,
        &zone_inputs(st.zones()),
        &inputs,
        &gates,
        &CONNECTORS,
    )
    .map_err(|e| RunError::stage(Stage::ConnectZones, format!("external stations: {e}")))?;
    Ok((model, gates.iter().map(StationGate::station_id).collect()))
}

/// Count feasible round trips, not just any one-way contact. Some boundary
/// roads only graze the region and serve no zone before they cross back.
fn reachable_zones(ff: &tm_roadnet::CarSkims, z: usize) -> Vec<usize> {
    (z..ff.zones())
        .map(|i| {
            (0..z)
                .filter(|&j| ff.time(i, j).is_finite() && ff.time(j, i).is_finite())
                .count()
        })
        .collect()
}

/// A resume must preserve the same physical crossing constraints.
pub fn station_model(st: &RegionState, setup: &ExternalSetup) -> Result<ZoneModel> {
    let (model, ids) = connect_stations(st, &setup.stations)?;
    let ff = model
        .free_flow_skims()
        .map_err(|e| RunError::stage(Stage::ConnectZones, format!("external stations: {e}")))?;
    if ids != setup.gated_stations || reachable_zones(&ff, setup.zones) != setup.reachable_zones {
        return Err(RunError::stage(
            Stage::ConnectZones,
            "the saved boundary connections differ from the current network. Start a new run.",
        ));
    }
    Ok(model)
}

/// Employed persons by home zone, from the run's `inputs/` files.
pub fn workers_by_zone(inputs: &Path, zones: usize) -> Result<Vec<f64>> {
    let err =
        |p: &Path, e: String| RunError::stage(Stage::ConnectZones, format!("{}: {e}", p.display()));
    let hh_path = inputs.join("households.csv");
    let mut rdr = csv::Reader::from_path(&hh_path).map_err(|e| err(&hh_path, e.to_string()))?;
    let head = rdr
        .headers()
        .map_err(|e| err(&hh_path, e.to_string()))?
        .clone();
    let col = |h: &csv::StringRecord, name: &str, p: &Path| {
        h.iter()
            .position(|c| c == name)
            .ok_or_else(|| err(p, format!("no {name} column")))
    };
    let (ih, iz) = (col(&head, "HHID", &hh_path)?, col(&head, "TAZ", &hh_path)?);
    let mut zone_of: BTreeMap<i64, usize> = BTreeMap::new();
    for r in rdr.records() {
        let r = r.map_err(|e| err(&hh_path, e.to_string()))?;
        let h: i64 = r[ih]
            .parse()
            .map_err(|_| err(&hh_path, "bad HHID".into()))?;
        let z: i64 = r[iz].parse().map_err(|_| err(&hh_path, "bad TAZ".into()))?;
        if z >= 1 && (z as usize) <= zones {
            zone_of.insert(h, (z - 1) as usize);
        }
    }
    let pp_path = inputs.join("persons.csv");
    let mut rdr = csv::Reader::from_path(&pp_path).map_err(|e| err(&pp_path, e.to_string()))?;
    let head = rdr
        .headers()
        .map_err(|e| err(&pp_path, e.to_string()))?
        .clone();
    let (ih, ie) = (
        col(&head, "household_id", &pp_path)?,
        col(&head, "pemploy", &pp_path)?,
    );
    let mut w = vec![0.0; zones];
    for r in rdr.records() {
        let r = r.map_err(|e| err(&pp_path, e.to_string()))?;
        // pemploy 1 full time, 2 part time (prototype_mtc).
        if matches!(r[ie].trim(), "1" | "2")
            && let Ok(h) = r[ih].parse::<i64>()
            && let Some(&z) = zone_of.get(&h)
        {
            w[z] += 1.0;
        }
    }
    Ok(w)
}

/// Jobs by LODES sector and households, by zone.
fn activity(st: &RegionState) -> Vec<ZoneActivity> {
    let zones = st.zones();
    let lu = st.land_use();
    let index: BTreeMap<&str, usize> = zones
        .zones
        .iter()
        .enumerate()
        .map(|(i, z)| (z.geoid.as_str(), i))
        .collect();
    let mut out: Vec<ZoneActivity> = lu
        .rows
        .iter()
        .map(|r| ZoneActivity {
            jobs_by_sector: vec![0.0; 20],
            households: r.TOTHH as f64,
        })
        .collect();
    if let Some(jobs) = &st.jobs {
        let cols: Vec<Option<usize>> = (1..=20)
            .map(|k| jobs.columns.iter().position(|c| *c == format!("CNS{k:02}")))
            .collect();
        for (block, counts) in &jobs.blocks {
            let Some(&z) = block.get(..12).and_then(|bg| index.get(bg)) else {
                continue;
            };
            for (k, c) in cols.iter().enumerate() {
                if let Some(c) = c {
                    out[z].jobs_by_sector[k] += counts[*c] as f64;
                }
            }
        }
    }
    out
}

/// Builds the setup and the zone model with stations. Raises the notices.
pub fn build(ctx: &mut RunContext<'_>, st: &RegionState) -> Result<(ExternalSetup, ZoneModel)> {
    let stage = Stage::ConnectZones;
    let net = st.network();
    let zones = st.zones();
    let z = zones.len();
    let region = st.region().clone();
    let mut setup = ExternalSetup {
        zones: z,
        ..ExternalSetup::default()
    };

    // Stations.
    let (mut cx, mut cy) = (0.0, 0.0);
    for zn in &zones.zones {
        cx += zn.centroid.lon;
        cy += zn.centroid.lat;
    }
    let center = LonLat {
        lon: cx / z as f64,
        lat: cy / z as f64,
    };
    setup.crossings = net.boundary_crossings.len();
    let (mut found, skipped) = stations::group_crossings(net, z as i64 + 1, center);
    setup.crossings_skipped = skipped;
    let outside = &net.outside_roads;
    setup.returning_roads = stations::list_stretches(&outside.stretches, center);
    setup.ending_roads = stations::list_stretches(&outside.ending, center);
    let long: Vec<_> = outside
        .stretches
        .iter()
        .filter(|s| s.length_mi >= factors::LONG_RETURN_MI)
        .cloned()
        .collect();
    setup.long_returns = stations::list_stretches(&long, center);
    // Each station must serve at least one zone in both directions.
    // In a region split by a bay or a county line, requiring access to
    // every zone would wrongly discard valid stations on each shore.
    let (mut xm, mut gates) = connect_stations(st, &found)?;
    let ff = xm
        .free_flow_skims()
        .map_err(|e| RunError::stage(stage, format!("external stations: {e}")))?;
    let reach = reachable_zones(&ff, z);
    let ff = if reach.contains(&0) {
        let mut kept = Vec::new();
        for (k, s) in found.into_iter().enumerate() {
            if reach[k] > 0 {
                kept.push(s);
            } else {
                setup.stations_dropped.push(s.label());
            }
        }
        for (k, s) in kept.iter_mut().enumerate() {
            s.id = z as i64 + 1 + k as i64;
        }
        found = kept;
        (xm, gates) = connect_stations(st, &found)?;
        xm.free_flow_skims()
            .map_err(|e| RunError::stage(stage, format!("external stations: {e}")))?
    } else {
        ff
    };
    let n = ff.zones();
    setup.reachable_zones = reachable_zones(&ff, z);
    setup.gated_stations = gates;
    let conn_nodes: Vec<i64> = xm
        .connectors
        .iter()
        .filter(|c| c.mode == tm_roadnet::Mode::Car)
        .map(|c| c.node_id)
        .collect();
    let usable = usable_links(net, &conn_nodes);
    setup.usable_edge_links = net
        .car
        .links
        .iter()
        .zip(&usable)
        .filter(|(l, u)| **u && !l.core)
        .map(|(l, _)| l.id)
        .collect();

    // Data, from the cache only.
    let mut s = ctx.session(false)?;
    let pop_year = st.population.as_ref().map(|p| p.acs_year);
    let (data, counties) = ExternalData::read_with_names(&mut s, &region, pop_year);
    ctx.take_ledger(&mut s);
    let zone_of_bg: BTreeMap<String, usize> = zones
        .zones
        .iter()
        .enumerate()
        .map(|(i, zn)| (zn.geoid.clone(), i))
        .collect();
    let inputs = FillInputs {
        net,
        usable: &usable,
        region: &region,
        zone_of_bg,
        ff_time: &ff.time_min,
        n,
        workers: workers_by_zone(&ctx.paths.inputs, z)?,
        population: st.population.as_ref().map_or(0.0, |p| p.persons as f64),
        activity: activity(st),
        jobs_known: st.jobs.is_some(),
    };
    fill(&mut setup, found, &inputs, &data);
    setup.outside_counties = setup
        .lodes
        .as_ref()
        .and_then(|flows| flows.outside_counties(counties.as_ref()));
    setup.period_hours =
        crate::check::trip_matrix_periods(&ctx.opts.pack_dir, &ctx.paths.configs_override())
            .map_err(|e| RunError::stage(stage, format!("the periods' clock hours: {e}")))?;

    notices(
        &mut |warning, topic, text| {
            if warning {
                ctx.warning(topic, text)
            } else {
                ctx.info(topic, text)
            }
        },
        &setup,
    );
    Ok((setup, xm))
}

/// The datasets external travel reads, each as read from the cache or the
/// reason it could not be. A missing dataset leaves its piece out.
pub struct ExternalData {
    pub hpms: std::result::Result<tm_data::hpms::HpmsRegion, String>,
    pub lodes: std::result::Result<tm_data::lodes::LodesRegion, String>,
    /// Other states' LODES files; `None` when the region's own could not be
    /// read.
    pub outbound: Option<std::result::Result<tm_data::lodes_external::LodesOutbound, String>>,
    /// ACS B08301 for the region, from the population's release.
    pub commute_acs: std::result::Result<crate::work_from_home::CommuteAcs, String>,
    /// County internal points (Census Gazetteer) by five-digit GEOID.
    pub counties: std::result::Result<BTreeMap<String, LonLat>, String>,
}

impl ExternalData {
    /// Reads every dataset through `s` (the run passes a session that reads
    /// only the cache). `acs_year` is the population's ACS release.
    pub fn read(
        s: &mut tm_data::DataSession,
        region: &tm_data::Region,
        acs_year: Option<u16>,
    ) -> ExternalData {
        Self::read_with_names(s, region, acs_year).0
    }

    // The same Gazetteer file supplies routing points and display names.
    fn read_with_names(
        s: &mut tm_data::DataSession,
        region: &tm_data::Region,
        acs_year: Option<u16>,
    ) -> (ExternalData, Option<tm_data::region::CountyList>) {
        let hpms = s
            .hpms(region, YearChoice::Latest)
            .map_err(|e| e.to_string());
        let lodes = s.commuting_lodes(region).map_err(|e| e.to_string());
        let outbound = match &lodes {
            Ok(l) => Some(s.lodes_outbound(region, l).map_err(|e| e.to_string())),
            Err(_) => None,
        };
        let commute_acs = match acs_year {
            Some(y) => crate::work_from_home::read_commute_acs(s, region, y),
            None => Err("the population's ACS release is not known".to_string()),
        };
        let names = s.county_list(YearChoice::Latest);
        let counties = names
            .as_ref()
            .map(|c| {
                c.counties
                    .iter()
                    .map(|x| (x.fips.geoid(), x.internal_point))
                    .collect()
            })
            .map_err(|e| e.to_string());
        let data = ExternalData {
            hpms,
            lodes,
            outbound,
            commute_acs,
            counties,
        };
        (data, names.ok())
    }
}

/// What [`fill`] reads from the region besides the datasets.
pub struct FillInputs<'a> {
    pub net: &'a tm_roadnet::RoadNetwork,
    /// Per car link: usable by assigned traffic ([`usable_links`]).
    pub usable: &'a [bool],
    pub region: &'a tm_data::Region,
    /// Block group GEOID (12 digits) to zone index.
    pub zone_of_bg: BTreeMap<String, usize>,
    /// Free-flow drive minutes between zones and then stations, `n x n`.
    pub ff_time: &'a [f64],
    pub n: usize,
    /// Model workers by home zone.
    pub workers: Vec<f64>,
    pub population: f64,
    pub activity: Vec<ZoneActivity>,
    /// LODES jobs by block were kept, so trucks can use jobs by sector.
    pub jobs_known: bool,
}

/// Sizes the stations and builds through trips, commuting, non-work
/// weights, and truck generation from `data`. A dataset that could not be
/// read leaves its piece out and adds a sentence to `setup.not_modeled`.
pub fn fill(
    setup: &mut ExternalSetup,
    mut found: Vec<Station>,
    inp: &FillInputs<'_>,
    data: &ExternalData,
) {
    let z = setup.zones;
    let n = inp.n;
    let ff = inp.ff_time;

    // Station volumes.
    match &data.hpms {
        Ok(h) => {
            let mut links = links_from_roadnet(inp.net, &[]);
            for (m, u) in links.iter_mut().zip(inp.usable) {
                m.assignable = *u;
            }
            let matches = match_sections(&links, h, &MatchOptions::default());
            setup.class_defaults = stations::size_stations(&mut found, inp.net, &matches, h);
            let inventory = corridor::identify(&found, inp.net, h, &matches);
            setup.corridor_skips = inventory.skipped;
            for c in inventory.corridors {
                if c.station_ids
                    .iter()
                    .all(|id| setup.gated_stations.contains(id))
                {
                    setup.corridors.push(c);
                } else {
                    setup.corridor_skips.push(format!(
                        "{} lacks directionally verified connections at both gates",
                        c.road
                    ));
                }
            }
        }
        Err(e) => {
            setup.not_modeled.push(format!(
                "Traffic at external stations: the HPMS traffic counts could not be read ({e}), so stations carry commuters only, with no through, non-work, or truck traffic."
            ));
            for st in &mut found {
                st.volume_source = "no HPMS data: no volume".into();
            }
        }
    }
    setup.stations = found;
    let ns = setup.stations.len();

    // Through trips.
    setup.population = inp.population;
    setup.through_shares = setup
        .stations
        .iter()
        .map(|s| factors::through_share(s.class, setup.population))
        .collect();
    let target: Vec<f64> = setup
        .stations
        .iter()
        .zip(&setup.through_shares)
        .map(|(s, sh)| s.aadt * sh)
        .collect();
    let stn = &setup.stations;
    let allowed = |i: usize, j: usize| {
        through::pair_allowed(&stn[i], &stn[j])
            && ff[(z + i) * n + z + j].is_finite()
            && ff[(z + j) * n + z + i].is_finite()
    };
    // Modlin's distribution equations seed the pairs this model allows.
    let modlin = through::modlin_percent(stn, &setup.through_shares);
    let seed = |i: usize, j: usize| {
        if allowed(i, j) {
            through::modlin_seed(&modlin, ns, i, j)
        } else {
            0.0
        }
    };
    let base = through::balance_seeded(&target, &seed);

    // Commuting.
    setup.workers = inp.workers.clone();
    setup.out_share = vec![0.0; z];
    let mut by_station = vec![0.0; ns];
    let split = data.lodes.as_ref().map_err(Clone::clone).and_then(|l| {
            let ob = match &data.outbound {
                Some(Ok(o)) => Some(o),
                Some(Err(e)) => {
                    setup.not_modeled.push(format!(
                        "Residents who work in other states: the other states' LODES files could not be read ({e}), so only residents who work in the region's own states count as working outside."
                    ));
                    None
                }
                None => None,
            };
            commute::split_lodes(inp.region, l, ob, &inp.zone_of_bg)
    });
    match split {
        Ok(split) => {
            setup.out_share = (0..z).map(|k| split.out_share(k)).collect();
            let f = match &data.commute_acs {
                Ok(a) => CommuteFactors::new(
                    a.workers,
                    a.car,
                    a.at_home,
                    match &a.vintage_note {
                        Some(note) => format!("{}; {note}", a.source()),
                        None => a.source(),
                    },
                ),
                Err(e) => {
                    setup.not_modeled.push(format!(
                        "Work from home and car share of commuters: ACS table B08301 could not be read ({e}), so every commuter is taken to drive and none to work at home."
                    ));
                    CommuteFactors::new(
                        1.0,
                        1.0,
                        0.0,
                        "not available; every commuter taken to drive".into(),
                    )
                }
            };
            let points = match &data.counties {
                Ok(c) => CountyPoints::new(c.clone()),
                Err(e) => {
                    setup.not_modeled.push(format!(
                        "Commuting across the edge: the Census Gazetteer county list could not be read ({e}), so commuters cannot be sent to a station."
                    ));
                    CountyPoints::new(BTreeMap::new())
                }
            };
            let skim = |o: usize, d: usize| ff[o * n + d];
            setup.commute =
                commute::route(&split, &setup.workers, &setup.stations, &points, &f, &skim);
            for fl in &setup.commute.flows {
                by_station[fl.station] += 2.0 * fl.vehicle_trips_each_way;
            }
            setup.factors = Some(f);
            setup.lodes = Some(split);
        }
        Err(e) => setup.not_modeled.push(format!(
            "Commuting across the edge: LODES flows could not be read ({e}), so no commuter crosses the boundary and residents' work tours stay inside."
        )),
    }
    setup.through = corridor::constrain(&mut setup.corridors, stn, &by_station, base, &seed);
    setup.through.different_route_trips = through::different_route_trips(&setup.through, stn);
    for (k, s) in stn.iter().enumerate() {
        if s.aadt > 0.0 && target[k] != setup.through.target[k] {
            setup.through_shares[k] = setup.through.target[k] / s.aadt;
        }
    }
    setup.split = split_stations(&setup.stations, &setup.through, &by_station);

    // Non-work weights and truck generation.
    let act = &inp.activity;
    let r = factors::NONWORK_ATTRACTION;
    setup.nonwork_weight = act
        .iter()
        .map(|a| {
            r.households * a.households
                + r.basic * a.jobs_in(NCHRP_GROUPS[0].1)
                + r.retail * a.jobs_in(NCHRP_GROUPS[1].1)
                + r.service * a.jobs_in(NCHRP_GROUPS[2].1)
        })
        .collect();
    setup.truck_ends = TruckClass::ALL
        .iter()
        .map(|c| trucks::generate(act, *c))
        .collect();
    if !inp.jobs_known {
        setup.not_modeled.push(
            "Truck generation by sector: the LODES jobs by block were not kept, so trucks come from households alone."
                .into(),
        );
    }
}

fn thousands(x: f64) -> String {
    tm_check::report::thousands(x)
}

/// The notices: every factor with its source, and what is left out.
/// `say(warning, topic, text)` receives each.
pub fn notices(say: &mut dyn FnMut(bool, &str, String), s: &ExternalSetup) {
    let counted = s.stations.iter().filter(|x| x.count.is_some()).count();
    let skipped: Vec<String> = s
        .crossings_skipped
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    say(
        false,
        "external-stations",
        format!(
            "External stations: {} roads leave the region ({} crossing links of the OpenStreetMap network at the edge of the study area, joined into one station per road). {} stations take their daily volume from an HPMS count within {:.0} m on the same road; the rest take the median AADT of the region's HPMS count sections of their class outside urban areas (a stated default). Crossings left out: {}. Ramps are covered by the freeway beside them; local roads carry no HPMS count and little traffic across a county line, and are not modeled. Station volumes are in results/external_stations.csv. This program's judgment: the joining distances ({:.0} m for one road, {:.0} m for carriageways) and the count search distance.",
            s.stations.len(),
            s.crossings,
            counted,
            factors::COUNT_SEARCH_M,
            if skipped.is_empty() {
                "none".to_string()
            } else {
                skipped.join(", ")
            },
            factors::SAME_ROAD_JOIN_M,
            factors::CARRIAGEWAY_JOIN_M
        ),
    );
    if !s.returning_roads.is_empty() {
        say(
            false,
            "external-stations",
            format!(
                "{} road(s) leave the counties and come back within the mapped area, so the places where they cross are not stations: {}. The model treats each outside stretch as part of the study area. A freeway, expressway or principal arterial that leads away from a stretch gets a station there, unless it already has one at the county line. A smaller road gets one only if it carries the number or name of the returning road. The traffic of the others is missing. Check these roads on a map.",
                s.returning_roads.len(),
                s.returning_roads.join("; ")
            ),
        );
    }
    if !s.ending_roads.is_empty() {
        say(
            false,
            "external-stations",
            format!(
                "{} more road(s) leave the counties and end on one of those outside stretches. A main road that leads away from there has its own station, so the places where these cross are not stations: {}.",
                s.ending_roads.len(),
                s.ending_roads.join("; ")
            ),
        );
    }
    if !s.long_returns.is_empty() {
        say(
            true,
            "external-stations",
            format!(
                "{} road(s) run {:.0} miles or more outside the counties before they come back under the same number or name: {}. Neither crossing is a station, so the model has no traffic to or from the places they pass on the way. Add the neighboring county to the study if that traffic matters.",
                s.long_returns.len(),
                factors::LONG_RETURN_MI,
                s.long_returns.join("; ")
            ),
        );
    }
    let borrowed: Vec<String> = s
        .stations
        .iter()
        .filter(|st| st.from_outside_stretch)
        .map(|st| {
            format!(
                "{}, {} vehicles a day ({})",
                st.label(),
                thousands(st.aadt),
                st.volume_source
            )
        })
        .collect();
    if !borrowed.is_empty() {
        say(
            true,
            "external-stations",
            format!(
                "{} station(s) are outside the counties, where a road leads away from one that leaves and comes back: {}. The model loads traffic counts for the study counties only, so such a station can lack its road's own count and take a typical volume, or none. Traffic that stays outside on that road never enters the counties, but the model treats the whole volume as traffic to, from or through the study area. Check each volume, and whether the same road already has a station at the county line under another number. Adding the neighboring county to the study avoids both problems.",
                borrowed.len(),
                borrowed.join("; ")
            ),
        );
    }
    let corner: Vec<String> = s
        .stations
        .iter()
        .filter(|st| st.both_ends)
        .map(|st| format!("{}, {} vehicles a day", st.label(), thousands(st.aadt)))
        .collect();
    if !corner.is_empty() {
        say(
            true,
            "external-stations",
            format!(
                "{} station(s) may stand for both ends of a road that crosses a small part of the counties: {}. Its crossings lead out in different directions but are close enough to count as one place. Traffic that only passes through that corner is then treated as traffic to, from or through the whole study area. Check each one on a map.",
                corner.len(),
                corner.join("; ")
            ),
        );
    }
    let disagree: Vec<String> = s
        .stations
        .iter()
        .filter_map(|st| {
            let c = st.count.as_ref()?;
            let (lo, hi) = c.route_range?;
            Some(format!("{} ({}, from {lo} to {hi})", st.label(), c.aadt))
        })
        .collect();
    if !disagree.is_empty() {
        say(
            true,
            "external-stations",
            format!(
                "At {} station(s) the traffic counts on the route within {:.0} m disagree: the highest is at least {} times the lowest. Each station uses the nearest count, listed first with the range: {}. Confirm the right count with the agency that publishes it.",
                disagree.len(),
                factors::COUNT_SEARCH_M,
                factors::COUNT_SPREAD,
                disagree.join("; ")
            ),
        );
    }
    if !s.stations_dropped.is_empty() {
        say(
            true,
            "external-stations",
            format!(
                "The model left {} crossings out of station demand. None connects to a zone in both directions without an intermediate crossing at another verified station. The affected roads are {}.",
                s.stations_dropped.len(),
                s.stations_dropped.join("; ")
            ),
        );
    }
    let ordinary = s.stations.len().saturating_sub(s.gated_stations.len());
    say(
        ordinary > 0,
        "station-routing",
        format!(
            "Trips at {} of {} boundary stations must use the station’s own road in the correct direction. A trip with a station endpoint cannot pass through another verified station on the way. Trips between two local zones may still cross the boundary and return. Both types of traffic share road capacity. At {ordinary} stations the network does not establish both directions, so trips may use another crossing. The station audit compares trip ends with all traffic on the same roads.",
            s.gated_stations.len(),
            s.stations.len()
        ),
    );
    if !s.corridor_skips.is_empty() {
        say(
            false,
            "freeway-corridor-screen",
            format!(
                "The model retained the population-based assumption on these routes because it could not verify every access movement. {}",
                s.corridor_skips.join(". ")
            ),
        );
    }
    if !s.corridors.is_empty() {
        say(false, "freeway-corridor-method", corridor::METHOD.into());
    }
    for c in &s.corridors {
        say(
            true,
            "freeway-corridor",
            format!(
                "{} between stations {} and {}. HPMS {} reports {} and {} daily crossings and {} on {} ramps. The conditional minimum is {:.1} direct trips and the largest feasible total with these commuters and truck counts is {:.1}. {} Use the ramp and gate counts to check accounting only. Verify coverage and count dates locally.",
                c.road,
                c.station_ids[0],
                c.station_ids[1],
                c.layer.year,
                c.gate_aadt[0],
                c.gate_aadt[1],
                c.ramp_aadt,
                c.ramps.len(),
                c.conditional_minimum,
                c.feasible_maximum,
                c.reason
            ),
        );
    }
    let through_target: f64 = s.through.target.iter().sum();
    let through_got: f64 = s.through.achieved.iter().sum();
    let excess: f64 = s.split.iter().map(|x| x.through_over_count).sum();
    say(
        false,
        "through-vehicles",
        "For any reserved freeway pair, the model keeps room for commuters at both ends and adjusts the truck mix within both stations’ counts. For other pairs of boundary stations the model starts with their mean truck shares. If the total for either truck type exceeds a station's count, the model reduces that type on all pairs at the station. Each pair uses the tighter limit at its two ends. Remaining through vehicles count as cars.".into(),
    );
    if excess > 1e-6 {
        let ids: Vec<_> = s
            .stations
            .iter()
            .zip(&s.split)
            .filter(|(_, split)| split.through_over_count > 1e-6)
            .map(|(station, _)| station.label())
            .collect();
        say(
            true,
            "through-vehicles",
            format!(
                "Through cars and counted trucks exceed the available daily traffic by {:.1} vehicles across these stations. {}. The model keeps this excess. See through_over_count and the separate commuter excess in external_stations.csv.",
                excess,
                ids.join(", ")
            ),
        );
    }
    say(
        false,
        "through-trips",
        format!(
            "The initial through shares are this app's assumptions. {NCHRP_716}, pages 50 and 51, gives examples from a formula that also uses traffic and truck volumes. The report cautions against transferring through-trip tables. This app interpolates between the examples at 50,000 and 100,000 people, holds the endpoints outside this range and applies Interstate examples to all freeways and expressways. With {} people it starts at {:.0} percent for freeways and expressways and {:.0} percent for principal arterials. The model excludes lower road classes from through pairs. The report also suggests considering short, logical paths on those roads. Review local routes before accepting a zero estimate. Any direct freeway reservations documented separately replace the starting shares at both gates. For other pairs, this model requires a path each way and more than {THROUGH_MIN_ANGLE_DEG:.0} degrees between the outward headings at the boundary. Each remaining pair starts from Modlin's distribution equation for the destination station's class, from {}. The percentage of a station's through trips that go to another is -2.70 + 0.21 x the destination's through percentage + 67.86 when both stations are on the same numbered route, for a freeway or expressway destination, and -7.40 + 0.55 x the destination's through percentage + 45.62 x its share of the daily traffic at all stations + 24.68 on the same route, for a principal arterial destination. The model clips each directional value at zero before taking the mean. A common route adds weight. A pair with zero weight in both directions carries no trips. {} The model balanced the remaining table by the Fratar method in {} rounds. The stations had a daily target of {} through crossings and the pairs accounted for {}{}. Each through trip passes two stations, so it is {} through trips a day, of which {} ({:.1} percent) run between stations on different routes.",
            thousands(s.population),
            100.0 * factors::through_share(factors::StationClass::Freeway, s.population),
            100.0 * factors::through_share(factors::StationClass::PrincipalArterial, s.population),
            factors::MODLIN_SOURCE,
            factors::MODLIN_VERIFY,
            s.through.rounds,
            thousands(through_target),
            thousands(through_got),
            if through_got + 0.5 < through_target {
                ". The rest could not be paired and stays with the stations' other traffic"
            } else {
                ""
            },
            thousands(s.through.total()),
            thousands(s.through.different_route_trips),
            if s.through.total() > 0.0 {
                100.0 * s.through.different_route_trips / s.through.total()
            } else {
                0.0
            }
        ),
    );
    if let (Some(f), Some(l)) = (&s.factors, &s.lodes) {
        let removed: f64 = s.out_share.iter().zip(&s.workers).map(|(a, b)| a * b).sum();
        say(
            false,
            "external-commuting",
            format!(
                "Commuting across the edge, from LODES: {} primary jobs in other places are held by the region's residents and {} jobs in the region by people who live outside ({} jobs could not be placed in a zone). The resident model still places every worker inside the region; for each home zone, the LODES share of its residents' jobs that lie outside ({:.1} percent across the region, {} of the model's {} workers) is taken out of the zone's work tours and at-work subtours when they load the roads, and commuting trips to the boundary carry those workers instead. Workers who live outside are added as LODES counts them. Workers at home are taken out once on each side: the resident model's work-from-home step (on in every run, aimed at the same ACS share) leaves them without a work tour, so the work-tour trips taken out are those of residents who travel, and the commuting trips put back are scaled by the same ACS share not at home. The resident model's share at home varies by zone with MWCOG's coefficients, while the commuting trips use the region's share. Each commuter makes {:.3} vehicle trips a day: {} trips a day worked x {:.2} working on an average weekday ({ATUS_2024}) x {:.3} not working from home x {:.3} by car, truck, or van ({}) / {:.2} persons per vehicle on home-based work trips ({NCHRP_716}, Table 4.16, 2009 NHTS). The return trip is this program's judgment. Each flow is split across the stations by a logit on route time: the free-flow drive to the station plus a straight line from the station to the work or home county's internal point (Census Gazetteer) at 60 mph on freeways, 50 on principal arterials, 45 on minor arterials, and 35 on collectors (this program's judgment). A station's share is exp(-{:.4} x minutes beyond the fastest station) over the sum. No published source gives this parameter for station choice; it is the donor model's own weight on drive time between its two drive-alone routes, 2 x 0.0134 / (0.72 x 0.35) per minute one way (coef_ivt_work and the AUTO and DRIVEALONE nest coefficients in tour_mode_choice_coefficients.csv; the 2 because the donor counts the time both ways and a commuter uses the station both ways). It was not tuned to counts. [VERIFY: that the donor's free-versus-toll route sensitivity suits the choice among boundary stations.] {} residents and {} non-residents could not be sent to a station.",
                thousands(l.total_out()),
                thousands(l.total_in()),
                thousands(l.unzoned),
                100.0 * removed / s.workers.iter().sum::<f64>().max(1.0),
                thousands(removed),
                thousands(s.workers.iter().sum()),
                f.vehicle_trips_per_worker(),
                f.trips_per_day,
                f.share_working_on_a_weekday,
                1.0 - f.work_from_home_share,
                f.auto_share,
                f.acs_source,
                f.occupancy,
                factors::station_choice_dispersion_per_min(),
                thousands(s.commute.unrouted_residents),
                thousands(s.commute.unrouted_inbound)
            ),
        );
        if let Some(basis) = &l.basis {
            if !basis.earlier_states.is_empty() {
                let earlier = basis
                    .earlier_states
                    .iter()
                    .map(|st| {
                        format!(
                            "{} ({}), {} jobs",
                            st.usps,
                            st.year.unwrap_or_default(),
                            st.jobs_from_region
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                say(
                    true,
                    "external-commuting",
                    format!(
                        "The model supplements {} primary-job flows with the newest available earlier files for {earlier}. These older flows affect the shares used to load traffic. The comparison with {} residence counts excludes them.",
                        basis.study_year, basis.study_year
                    ),
                );
            }
            if !basis.missing_states.is_empty() {
                say(
                    true,
                    "external-commuting",
                    format!(
                        "No outbound LODES file was available for {}. Estimated boundary demand omits jobs in those places.",
                        basis.missing_states.join(", ")
                    ),
                );
            }
        }
        let unplaced = s.commute.unrouted_residents + s.commute.unrouted_inbound;
        if unplaced > 0.0 {
            say(
                true,
                "external-commuting",
                format!(
                    "No usable round trip through a station was available for {:.1} residents working outside or {:.1} people commuting in. Their estimated {:.1} daily vehicle trips are missing from the road loads. The outside-work share still reduces internal work travel.",
                    s.commute.unrouted_residents,
                    s.commute.unrouted_inbound,
                    unplaced * f.vehicle_trips_per_worker()
                ),
            );
        }
        if !s.commute.counties_by_state_point.is_empty() {
            say(
                true,
                "external-commuting",
                format!(
                    "Counties with no point in the Census Gazetteer list took their state's mean county point to choose a station: {}.",
                    s.commute.counties_by_state_point.join(", ")
                ),
            );
        }
        let over: f64 = s
            .split
            .iter()
            .map(|x| x.commute_over_count)
            .filter(|&v| v > 1e-6)
            .sum();
        if over > 0.0 {
            let list: Vec<String> = s
                .stations
                .iter()
                .zip(&s.split)
                .filter(|(_, x)| x.commute_over_count > 1e-6)
                .map(|(st, x)| format!("{} ({})", st.label(), thousands(x.commute_over_count)))
                .collect();
            say(
                true,
                "external-commuting",
                format!(
                    "At {} station(s), commuters routed there make more vehicle trips than the count leaves for trips with one end inside, by {} vehicle trips a day in all: {}. The commuters are kept, and the station then carries more than its count; non-work trips there are zero.",
                    list.len(),
                    thousands(over),
                    list.join("; ")
                ),
            );
        }
    }
    let nonwork: f64 = s.split.iter().map(|x| x.nonwork).sum();
    say(
        false,
        "external-nonwork",
        format!(
            "Non-work trips with one end inside: each station's cars that are neither through trips nor commuters, {} vehicle trips a day in all, half in and half out. They are spread over zones by a gravity model on each iteration's congested drive times (the mean of the five periods): a zone's pull is {NCHRP_716} Table 4.4's home-based nonwork attraction rates (model 3: 0.7 per household, 0.7 per basic job, 8.4 per retail job, 3.5 per service job), and friction is Table 4.5's gamma function for a small MPO (home-based nonwork, b = -1.017, c = -0.079, minutes; times under {} minute raised to it). Residents make some of these trips, and the resident model, which keeps every resident's trips inside the region, makes them a second time inside. To avoid counting them twice, {:.1} percent of each zone's non-work trips across the edge are taken as its residents'. That share is {}. That many vehicle trips come out of the zone's households' non-work tours when they load the roads, as for commuters who work outside. The zone of a crossing trip's inside end stands for the home zone (this program's judgment). {} The resident tables in results/ are not changed; summary.json gives the trips taken out each iteration.",
            thousands(nonwork),
            factors::MIN_GRAVITY_MINUTES,
            100.0 * factors::NONWORK_RESIDENT_SHARE,
            factors::NONWORK_RESIDENT_SOURCE,
            factors::NONWORK_RESIDENT_VERIFY
        ),
    );
    let ends: Vec<f64> = s.truck_ends.iter().map(|v| v.iter().sum()).collect();
    let ext_su: f64 = s.split.iter().map(|x| x.single_unit).sum();
    let ext_cu: f64 = s.split.iter().map(|x| x.combination).sum();
    say(
        false,
        "trucks",
        format!(
            "Trucks and commercial vehicles made in the region, from {QRFM_3}, Table 35 (the 1996 QRFM rates, trip ends per job or household per weekday): light commercial vehicles 1.110, 0.938, 0.888, and 0.437 per job in agriculture, mining, and construction; manufacturing, transportation, communications, utilities, and wholesale; retail; and office and services, and 0.251 per household; single-unit trucks 0.289, 0.242, 0.253, 0.068, and 0.099. QRFM's third edition prints the sum of the three classes (1.573, 1.284, 1.206, 0.514, 0.388, which {TMIP_COMMERCIAL} also gives as the 1996 totals) where its heavy-truck column should be, so combination trucks here are that total less the other two: 0.174, 0.104, 0.065, 0.009, and 0.038. [VERIFY: combination truck rates against the 1996 QRFM, Table 4.1, which could not be downloaded.] Jobs by sector are LODES workplace counts. That gives {} light, {} single-unit, and {} combination trip ends a day. Trips are spread by the QRFM gravity model with friction exp(c t): c = -0.08 light, -0.10 single unit, -0.03 combination (QRFM third edition, Table 36), on each iteration's congested drive times. Passenger car equivalents: 1.0 light, 1.5 single unit, 2.0 combination ({QRFM_3}, p. 180, citing the Highway Capacity Manual for level terrain). Trucks counted at stations with one end inside ({} single-unit and {} combination a day) go to zones by the same gravity model, and their trip ends come out of the zones' own (NCHRP 716 Section 4.6.1, step 5, does this for external-internal trips).",
            thousands(ends.first().copied().unwrap_or(0.0)),
            thousands(ends.get(1).copied().unwrap_or(0.0)),
            thousands(ends.get(2).copied().unwrap_or(0.0)),
            thousands(ext_su),
            thousands(ext_cu)
        ),
    );
    say(
        false,
        "external-time-of-day",
        format!(
            "Time of day, from {NCHRP_716} Table C.11 (2009 NHTS, auto modes, by the hour a trip starts), summed over the hours of each period the pack's trip matrices use: commuters going to work follow home-based work from home, and coming back follow home-based work to home; non-work and through cars follow all trips; trucks with an end in the region follow the nonhome-based distribution. [VERIFY: no national hourly truck distribution was found in a primary source; {FHWA_VVD_1997} describes a single business-day peak for such trucks, which the nonhome-based distribution has.] Through trucks are spread evenly over the day, as that report describes long-haul through trucks."
        ),
    );
    for m in &s.not_modeled {
        say(true, "external-not-modeled", m.clone());
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::reachable_zones;
    use tm_roadnet::CarSkims;

    #[test]
    fn a_station_needs_a_round_trip_to_the_same_zone() {
        let n = 5;
        let mut skims = CarSkims {
            zone_ids: (1..=5).collect(),
            time_min: vec![f64::INFINITY; n * n],
            distance_mi: vec![0.; n * n],
        };
        // Two internal zones. The first station serves just the first zone.
        // The second has one-way contact with each zone but no round trip.
        // The third serves both. Direct station-to-station paths do not count.
        for (o, d) in [
            (0, 2),
            (2, 0),
            (3, 0),
            (1, 3),
            (4, 0),
            (0, 4),
            (4, 1),
            (1, 4),
            (2, 3),
            (3, 2),
        ] {
            skims.time_min[o * n + d] = 1.0;
        }
        assert_eq!(reachable_zones(&skims, 2), [1, 0, 2]);
        assert!(reachable_zones(&skims, 5).is_empty());
    }
}

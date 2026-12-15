//! Live build of Chittenden County, Vermont (state 50, county 007), from the
//! cached OpenStreetMap region file and TIGER/Line boundaries.
//!
//! Run with
//! `cargo test -p tm-roadnet --test live_chittenden -- --ignored --nocapture`.
//! It reads `<repo>/.cache/tm-data/main/` in offline mode, which the
//! `tm-data` live tests fill (`cargo test -p tm-data -- --ignored`); it
//! downloads nothing.
//!
//! Zones are stand-ins: one per 2026 TIGER/Line block group, centered on the
//! Census internal point. No area types are supplied, so every link uses
//! the default area type (suburban).
//!
//! The skim check recomputes one zone pair's time and distance from the raw
//! OpenStreetMap tags and node coordinates with its own code ([`Raw`]): its
//! own speed parser, class mapping, typical-speed medians, signal grouping,
//! and lengths from `tm-data`'s distance function. It reads none of the
//! builder's stored link values (time, speed, posted speed, signals,
//! length, class); it uses a link only for the ways and points it follows.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::osm::{OsmNetworkData, OsmWay};

use tm_data::geo::RegionShape;
use tm_data::osm::OsmOptions;
use tm_data::tiger::TigerLayer;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};
use tm_roadnet::build::DropStage;
use tm_roadnet::geom::haversine_m;
use tm_roadnet::report::{car_link_table_csv, car_links_geojson, coverage, coverage_text};
use tm_roadnet::{
    Algorithm, BuildOptions, ConnectorOptions, LonLat, Mode, PeriodAssignmentInput, Polygon,
    VehicleClass, ZoneInput, build_network, connect_zones,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn region() -> Region {
    Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap()
}

/// Block group containing a point, by position in the zone list.
fn zone_at(zones: &[ZoneInput], p: LonLat) -> usize {
    zones
        .iter()
        .position(|z| z.polygon.as_ref().is_some_and(|poly| poly.contains(p)))
        .expect("the point lies in a block group")
}

fn tag<'a>(tags: &'a [(String, String)], key: &str) -> Option<&'a str> {
    tags.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// The test's own reading of the raw OpenStreetMap data.
struct Raw<'a> {
    osm: &'a OsmNetworkData,
    /// Intersection number of each signal node (nodes within 40 m joined).
    group: BTreeMap<i64, usize>,
    /// Typical posted speed, mph, by class.
    typical: BTreeMap<&'static str, f64>,
}

impl<'a> Raw<'a> {
    fn class(way: &OsmWay) -> Option<&'static str> {
        Some(match tag(&way.tags, "highway")? {
            "motorway" => "freeway",
            "motorway_link" | "trunk_link" => "ramp",
            "trunk" if tag(&way.tags, "expressway") == Some("yes") => "expressway",
            "trunk" | "primary" | "primary_link" | "secondary" | "secondary_link" => "arterial",
            "tertiary" | "tertiary_link" => "collector",
            "unclassified" | "residential" | "living_street" | "track" => "local",
            _ => return None,
        })
    }

    /// Posted speed in mph for travel along (`forward`) or against the way.
    fn posted(way: &OsmWay, forward: bool) -> Option<f64> {
        let key = if forward {
            "maxspeed:forward"
        } else {
            "maxspeed:backward"
        };
        let raw = tag(&way.tags, key).or_else(|| tag(&way.tags, "maxspeed"))?;
        let first = raw.split(';').next()?.trim().to_ascii_lowercase();
        let digits: String = first
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let v: f64 = digits.parse().ok()?;
        let mph = match first[digits.len()..].trim() {
            "mph" => v,
            "" | "km/h" | "kmh" | "kph" => v / 1.609344,
            _ => return None,
        };
        (5.0..=100.0).contains(&mph).then_some(mph)
    }

    fn signal(&self, node_id: i64) -> Option<&'a str> {
        let n = self.osm.node(node_id)?;
        (tag(&n.tags, "highway") == Some("traffic_signals")).then(|| {
            tag(&n.tags, "traffic_signals:direction")
                .or_else(|| tag(&n.tags, "direction"))
                .unwrap_or("both")
        })
    }

    /// True when the signal at a node applies to travel along (`forward`) or
    /// against its way.
    fn applies(&self, node_id: i64, forward: bool) -> bool {
        match self.signal(node_id) {
            Some("forward") => forward,
            Some("backward") => !forward,
            Some(_) => true,
            None => false,
        }
    }

    fn new(osm: &'a OsmNetworkData, county: &RegionShape) -> Self {
        // Signal nodes within 40 m of one another, joined into intersections.
        let sig: Vec<&tm_data::osm::OsmNode> = osm
            .nodes
            .iter()
            .filter(|n| tag(&n.tags, "highway") == Some("traffic_signals"))
            .collect();
        let mut g: Vec<usize> = (0..sig.len()).collect();
        loop {
            let mut changed = false;
            for i in 0..sig.len() {
                for j in 0..i {
                    if g[i] != g[j]
                        && (sig[i].lat_e7 - sig[j].lat_e7).abs() < 5000
                        && tm_data::geo::haversine_m(sig[i].lonlat(), sig[j].lonlat()) <= 40.0
                    {
                        let (lo, hi) = (g[i].min(g[j]), g[i].max(g[j]));
                        for x in g.iter_mut().filter(|x| **x == hi) {
                            *x = lo;
                        }
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        let group = sig.iter().zip(&g).map(|(n, &k)| (n.id, k)).collect();
        // Typical posted speed by class: the median, weighted by length
        // inside the county, over ways cars may use that carry a speed.
        let mut samples: BTreeMap<&'static str, Vec<(f64, f64)>> = BTreeMap::new();
        for w in &osm.ways {
            let Ok(p) = tm_roadnet::tags::car_passable(&w.tags) else {
                continue;
            };
            let (Some(class), Some(mph)) = (Self::class(w), Self::posted(w, p.forward)) else {
                continue;
            };
            if class == "ramp" || tag(&w.tags, "highway") == Some("track") {
                continue;
            }
            let m = county.length_inside_m(&osm.way_points(w));
            if m > 0.0 {
                samples.entry(class).or_default().push((mph, m));
            }
        }
        let mut typical = BTreeMap::new();
        for (class, mut v) in samples {
            let total: f64 = v.iter().map(|x| x.1).sum();
            if total / 1609.344 < tm_roadnet::defaults::TYPICAL_SPEED_MIN_MILES
                || v.len() < tm_roadnet::defaults::TYPICAL_SPEED_MIN_WAYS
            {
                continue;
            }
            v.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut run = 0.0;
            for (mph, m) in v {
                run += m;
                if run >= total / 2.0 {
                    typical.insert(class, mph);
                    break;
                }
            }
        }
        Raw {
            osm,
            group,
            typical,
        }
    }

    /// Miles, minutes, and signalized intersections for one direction of a
    /// link, from the raw ways it follows. `points` are the link's points in
    /// the direction of travel. Every link is suburban in this test.
    fn link(&self, way_ids: &[i64], points: &[LonLat]) -> (f64, f64, u32) {
        let e7 = |p: LonLat| ((p.lon * 1e7).round() as i64, (p.lat * 1e7).round() as i64);
        let ways: Vec<(&OsmWay, Vec<(i64, LonLat)>)> = way_ids
            .iter()
            .map(|id| {
                let w = self.osm.way(*id).unwrap();
                let nodes = w
                    .node_ids
                    .iter()
                    .filter_map(|n| self.osm.node(*n).map(|x| (*n, x.lonlat())))
                    .collect();
                (w, nodes)
            })
            .collect();
        // (meters, way, forward) for each step, and the signals met.
        let mut steps: Vec<(f64, &OsmWay, bool)> = Vec::new();
        let mut signals = 0u32;
        for i in 1..points.len() {
            let (a, b) = (e7(points[i - 1]), e7(points[i]));
            let mut found = false;
            'w: for (w, nodes) in &ways {
                for j in 0..nodes.len().saturating_sub(1) {
                    let (x, y) = (e7(nodes[j].1), e7(nodes[j + 1].1));
                    let forward = if (x, y) == (a, b) {
                        true
                    } else if (x, y) == (b, a) {
                        false
                    } else {
                        continue;
                    };
                    let at = if forward { j + 1 } else { j };
                    let node = nodes[at].0;
                    if self.applies(node, forward) {
                        let earlier: Vec<i64> = if forward {
                            nodes[..at].iter().map(|n| n.0).collect()
                        } else {
                            nodes[at + 1..].iter().map(|n| n.0).collect()
                        };
                        let paid = earlier.iter().any(|q| {
                            self.group.get(q) == self.group.get(&node) && self.applies(*q, forward)
                        });
                        signals += u32::from(!paid);
                    }
                    steps.push((
                        tm_data::geo::haversine_m(nodes[j].1, nodes[j + 1].1),
                        *w,
                        forward,
                    ));
                    found = true;
                    break 'w;
                }
            }
            assert!(found, "a step of the link is not on its ways");
        }
        let (mut miles, mut hours) = (0.0, 0.0);
        for (m, w, forward) in steps {
            let mi = m / 1609.344;
            let highway = tag(&w.tags, "highway").unwrap();
            let class = Self::class(w).unwrap();
            let posted = Self::posted(w, forward).or_else(|| {
                (class != "ramp" && highway != "track")
                    .then(|| self.typical.get(class).copied())
                    .flatten()
            });
            let mph = match posted {
                Some(p) if signals > 0 => 0.79 * p + 12.0,
                Some(p) if p > 50.0 => 0.88 * p + 14.0,
                Some(p) => 0.79 * p + 12.0,
                // No posted or typical speed: OSRM's 10 km/h on a track, else
                // MTC's suburban table.
                None if highway == "track" => 10.0 / 1.609344,
                None => match class {
                    "freeway" => 65.0,
                    "expressway" => 50.0,
                    "ramp" => 40.0,
                    "arterial" => 35.0,
                    _ => 30.0,
                },
            };
            miles += mi;
            hours += mi / mph;
        }
        hours += f64::from(signals) * 16.335 / 3600.0;
        // A one-lane section with alternating traffic runs at 0.4 of its speed.
        if ways
            .iter()
            .all(|(w, _)| tag(&w.tags, "oneway") == Some("alternating"))
        {
            hours /= 0.4;
        }
        (miles, hours * 60.0, signals)
    }
}

#[test]
#[ignore = "live: reads the cached Chittenden County OpenStreetMap and TIGER/Line files; run with --ignored"]
fn chittenden_network_live() {
    let mut opts = SessionOptions::new(repo_root().join(".cache").join("tm-data").join("main"));
    opts.mode = NetworkMode::Offline;
    let mut s = DataSession::new(opts).unwrap();
    let r = region();
    let t0 = Instant::now();
    let osm = s.osm_network(&r, &OsmOptions::default()).unwrap();
    let counties = s
        .tiger_boundaries(TigerLayer::County, &r, YearChoice::Latest)
        .unwrap();
    let bgs = s
        .tiger_boundaries(TigerLayer::BlockGroup, &r, YearChoice::Latest)
        .unwrap();
    println!(
        "== inputs: OSM {} ways, {} nodes, data timestamp {}; TIGER {} block groups ({}), read in {:.2} s",
        osm.ways.len(),
        osm.nodes.len(),
        osm.source.data_timestamp_utc,
        bgs.features.len(),
        bgs.year,
        t0.elapsed().as_secs_f64()
    );
    let county = RegionShape::from_boundaries(&counties, 0.0).unwrap();

    // ------------------------------------------------------------ build
    let t1 = Instant::now();
    let net = build_network(&osm, Some(&county), &BuildOptions::default());
    let build_s = t1.elapsed().as_secs_f64();
    println!(
        "== build: {:.2} s; car {} links / {} nodes; walk {} / {}; bicycle {} / {}",
        build_s,
        net.car.links.len(),
        net.car.nodes.len(),
        net.walk.links.len(),
        net.walk.nodes.len(),
        net.bike.links.len(),
        net.bike.nodes.len()
    );
    assert!(build_s < 30.0, "a county network builds in seconds");

    // Determinism: a second build is identical.
    let again = build_network(&osm, Some(&county), &BuildOptions::default());
    assert!(again == net, "two builds differ");
    println!("   CHECK: a second build is identical");

    // Coverage by class, inside the county.
    let cov = coverage(&net, true);
    println!("== car network inside the county, by class (2026 OSM, default area type suburban)");
    print!("{}", coverage_text(&cov));
    let cov_all = coverage(&net, false);
    println!(
        "   including roads outside the county: {} links, {:.1} miles, {:.1} lane-miles",
        cov_all.total.links, cov_all.total.length_mi, cov_all.total.lane_mi
    );

    // Cleaning.
    for c in [&net.car.cleaning, &net.walk.cleaning, &net.bike.cleaning] {
        println!(
            "== cleaning, {}: {} segments -> {} links before cleaning -> {} links, {} nodes; {} strongly connected parts, largest {} nodes; {} blocking nodes",
            c.mode.label(),
            c.segments,
            c.links_before_cleaning,
            c.final_links,
            c.final_nodes,
            c.components,
            c.largest_component_nodes,
            c.blocking_nodes
        );
        println!(
            "     kept outside the core (edge stubs): {} links, {:.2} mi ({:.2} mi inside the county)",
            c.edge_links, c.edge_length_mi, c.edge_length_inside_mi
        );
        for d in &c.dropped {
            println!(
                "     dropped {:<40} {:<14} {:>5} links {:>8.2} mi ({:.2} mi inside)",
                d.stage.label(),
                d.class,
                d.links,
                d.length_mi,
                d.length_inside_mi
            );
        }
        if c.mode == Mode::Car {
            for e in &c.excluded_ways {
                println!(
                    "     excluded {:<55} {:<16} {:>6} ways {:>8.1} mi",
                    e.reason.label(),
                    e.highway,
                    e.ways,
                    e.length_mi
                );
            }
        }
    }
    let lost_inside: f64 = net
        .car
        .cleaning
        .dropped
        .iter()
        .filter(|d| d.stage == DropStage::NotConnected)
        .map(|d| d.length_inside_mi)
        .sum();
    println!("   car length inside the county dropped as not connected: {lost_inside:.2} mi");

    println!("== tag issues: {:?}", net.tag_issues);
    println!("== notices ({}):", net.notices.len());
    for n in &net.notices {
        println!("   [{:?}/{}] {}", n.severity, n.topic, n.message);
    }

    // ------------------------------------------------------------ zones
    let zones: Vec<ZoneInput> = bgs
        .features
        .iter()
        .map(|f| ZoneInput {
            id: f.geoid.parse().unwrap(),
            centroid: f.internal_point,
            polygon: Some(Polygon::new(
                f.rings.iter().map(|r| r.points.clone()).collect(),
            )),
        })
        .collect();
    let t2 = Instant::now();
    let zm = connect_zones(&net, &zones, &ConnectorOptions::default()).unwrap();
    println!(
        "== connectors: {} zones, {} car / {} walk / {} bicycle connectors in {:.2} s",
        zones.len(),
        zm.connectors.iter().filter(|c| c.mode == Mode::Car).count(),
        zm.connectors
            .iter()
            .filter(|c| c.mode == Mode::Walk)
            .count(),
        zm.connectors
            .iter()
            .filter(|c| c.mode == Mode::Bike)
            .count(),
        t2.elapsed().as_secs_f64()
    );
    let mut per: std::collections::BTreeMap<usize, usize> = Default::default();
    for z in &zones {
        let n = zm
            .connectors
            .iter()
            .filter(|c| c.mode == Mode::Car && c.zone_id == z.id)
            .count();
        *per.entry(n).or_default() += 1;
    }
    let car_conn_mi: Vec<f64> = zm
        .connectors
        .iter()
        .filter(|c| c.mode == Mode::Car)
        .map(|c| c.length_mi)
        .collect();
    let longest = car_conn_mi.iter().cloned().fold(0.0, f64::max);
    println!(
        "   car connectors per zone (count: zones): {per:?}; mean length {:.3} mi, longest {:.3} mi; outside their zone: {}",
        car_conn_mi.iter().sum::<f64>() / car_conn_mi.len() as f64,
        longest,
        zm.connectors
            .iter()
            .filter(|c| c.mode == Mode::Car && c.outside_zone)
            .count()
    );
    for n in &zm.notices {
        println!("   [{:?}/{}] {}", n.severity, n.topic, n.message);
    }

    // ------------------------------------------------------------ skims
    let t3 = Instant::now();
    let ff = zm.free_flow_skims().unwrap();
    let car_s = t3.elapsed().as_secs_f64();
    let t4 = Instant::now();
    let walk = zm.walk_distance().unwrap();
    let bike = zm.bike_distance().unwrap();
    let wb_s = t4.elapsed().as_secs_f64();
    println!(
        "== skims for {} zones: car time and distance {:.2} s; walk and bicycle distance {:.2} s",
        zones.len(),
        car_s,
        wb_s
    );
    assert!(car_s < 30.0);

    let reach = zm.reachability().unwrap();
    for r in &reach {
        println!(
            "   reachability {}: {} of {} ordered zone pairs ({:.2} percent); zones with gaps: {:?}",
            r.mode.label(),
            r.reachable_pairs,
            r.pairs,
            100.0 * r.share(),
            r.zones_with_gaps
        );
    }
    // The plan's test for the network builder.
    assert_eq!(
        reach[0].reachable_pairs, reach[0].pairs,
        "every zone reaches every other by car"
    );

    let z = zones.len();
    let finite: Vec<f64> = ff
        .time_min
        .iter()
        .copied()
        .filter(|t| t.is_finite())
        .collect();
    println!(
        "   car free-flow time: mean {:.1} min, max {:.1} min; distance mean {:.2} mi",
        finite.iter().sum::<f64>() / finite.len() as f64,
        finite.iter().cloned().fold(0.0, f64::max),
        ff.distance_mi.iter().filter(|d| d.is_finite()).sum::<f64>() / finite.len() as f64
    );
    let ratio: Vec<f64> = (0..z * z)
        .filter(|&k| k / z != k % z && walk.distance_mi[k].is_finite())
        .map(|k| walk.distance_mi[k] / ff.distance_mi[k])
        .collect();
    let mut sorted = ratio.clone();
    sorted.sort_by(f64::total_cmp);
    println!(
        "   walk distance / car distance: median {:.3}, 5th percentile {:.3}, 95th {:.3}",
        sorted[sorted.len() / 2],
        sorted[sorted.len() / 20],
        sorted[sorted.len() * 19 / 20]
    );

    let mut br: Vec<f64> = (0..z * z)
        .filter(|&k| k / z != k % z && bike.distance_mi[k].is_finite())
        .map(|k| bike.distance_mi[k] / ff.distance_mi[k])
        .collect();
    br.sort_by(f64::total_cmp);
    println!(
        "   bicycle distance / car distance: median {:.3}, 5th percentile {:.3}, 95th {:.3}",
        br[br.len() / 2],
        br[br.len() / 20],
        br[br.len() * 19 / 20]
    );
    let fwy = |core: bool| -> f64 {
        net.car
            .links
            .iter()
            .filter(|l| {
                l.class == tm_roadnet::FacilityClass::Freeway && l.inside_region && l.core == core
            })
            .map(|l| l.length_mi)
            .sum()
    };
    println!(
        "   freeway carriageway miles inside the county: {:.2} usable between zones, {:.2} edge stubs",
        fwy(true),
        fwy(false)
    );

    // ------------------------------------------------- skim sanity check
    // Two named places: Burlington City Hall (149 Church Street, about
    // 44.4764 N, 73.2125 W) and the Five Corners in Essex Junction (about
    // 44.4904 N, 73.1110 W). Coordinates are read off the OSM map by hand;
    // they only pick the block groups.
    let bur = zone_at(
        &zones,
        LonLat {
            lon: -73.2125,
            lat: 44.4764,
        },
    );
    let ess = zone_at(
        &zones,
        LonLat {
            lon: -73.1110,
            lat: 44.4904,
        },
    );
    println!(
        "== skim check: Burlington City Hall in block group {} (zone {}), Essex Junction Five Corners in {} (zone {})",
        zones[bur].id, bur, zones[ess].id, ess
    );
    let path = zm.car_path(bur, ess, None).unwrap();
    let raw = Raw::new(&osm, &county);
    // The typical posted speeds the builder used, against the test's own medians.
    println!(
        "   typical posted speeds from the raw ways: {:?}",
        raw.typical
    );
    for ts in &net.typical_speeds {
        if ts.rural == Some(false) {
            assert_eq!(
                ts.posted_mph,
                raw.typical.get(ts.class.label()).copied(),
                "typical posted speed for {}",
                ts.class.label()
            );
        }
    }
    // (road, miles, minutes, signals)
    let mut by_road: Vec<(String, f64, f64, u32)> = Vec::new();
    let (mut hand_min, mut hand_mi) = (0.0, 0.0);
    for (id, fwd) in &path {
        let l = &net.car.links[(*id - 1) as usize];
        let mut pts = l.geometry.clone();
        if !*fwd {
            pts.reverse();
        }
        let (mi, min, sig) = raw.link(&l.osm_way_ids, &pts);
        hand_min += min;
        hand_mi += mi;
        let w = osm.way(l.osm_way_ids[0]).unwrap();
        let name = tag(&w.tags, "ref")
            .or(tag(&w.tags, "name"))
            .map(str::to_string)
            .unwrap_or_else(|| format!("({})", tag(&w.tags, "highway").unwrap_or("")));
        match by_road.last_mut() {
            Some(last) if last.0 == name => {
                last.1 += mi;
                last.2 += min;
                last.3 += sig;
            }
            _ => by_road.push((name, mi, min, sig)),
        }
    }
    let conn = |zi: usize, node: i64| {
        zm.connectors
            .iter()
            .find(|c| c.mode == Mode::Car && c.zone_id == zones[zi].id && c.node_id == node)
            .unwrap()
            .clone()
    };
    let first = &net.car.links[(path[0].0 - 1) as usize];
    let start_node = if path[0].1 {
        first.a_node
    } else {
        first.b_node
    };
    let last = &net.car.links[(path.last().unwrap().0 - 1) as usize];
    let end_node = if path.last().unwrap().1 {
        last.b_node
    } else {
        last.a_node
    };
    // Connectors: the straight line from the centroid to the node, at the
    // free-flow speed of the typical local posted speed.
    let local_mph = 0.79 * raw.typical["local"] + 12.0;
    let mut c_min = 0.0;
    let mut c_mi = 0.0;
    for (zi, node) in [(bur, start_node), (ess, end_node)] {
        let c = conn(zi, node);
        let n = net.car.node(node);
        let mi = tm_data::geo::haversine_m(
            zones[zi].centroid,
            LonLat {
                lon: n.lon,
                lat: n.lat,
            },
        ) / 1609.344;
        c_mi += mi;
        c_min += mi / local_mph * 60.0;
        assert!(c.length_mi <= tm_roadnet::zones::MAX_CONNECTOR_MILES);
    }
    println!("   road, miles, minutes, average mph, signalized intersections:");
    for (name, mi, t, sig) in &by_road {
        println!(
            "     {name:<24} {mi:>6.2} {t:>6.2} {:>6.1} {sig:>3}",
            mi / (t / 60.0)
        );
    }
    println!("   connectors: {c_mi:.3} mi at {local_mph:.2} mph = {c_min:.2} min");
    let hand_t = hand_min + c_min;
    let hand_d = hand_mi + c_mi;
    let straight = haversine_m(zones[bur].centroid, zones[ess].centroid) / 1609.344;
    // The shortest path by distance, from the same graph.
    let by_distance = zm
        .car
        .graph
        .skim("distance", &["distance", "time"])
        .unwrap();
    let (short_mi, short_min) = (by_distance.get(0, bur, ess), by_distance.get(1, bur, ess));
    println!(
        "   skim {:.3} min, {:.3} mi; from raw tags {:.3} min, {:.3} mi; straight line {:.2} mi; average {:.1} mph; shortest path {:.2} mi taking {:.2} min",
        ff.time(bur, ess),
        ff.distance(bur, ess),
        hand_t,
        hand_d,
        straight,
        hand_d / (hand_t / 60.0),
        short_mi,
        short_min
    );
    assert!(
        (ff.time(bur, ess) - hand_t).abs() < 1e-6,
        "skim time equals the time worked out from the raw tags"
    );
    assert!((ff.distance(bur, ess) - hand_d).abs() < 1e-6);
    // Plausibility, not arithmetic: between two town centers 5.5 miles
    // apart, the fastest path is not half again as long as the shortest
    // path, and it averages a speed a driver could hold on these roads.
    assert!(
        ff.distance(bur, ess) < 1.5 * short_mi,
        "the fastest path is {:.2} miles against a shortest path of {short_mi:.2}",
        ff.distance(bur, ess)
    );
    assert!(
        hand_d / (hand_t / 60.0) < 40.0,
        "average speed on the fastest path"
    );

    // ------------------------------------------------------ assignment
    // A made-up AM peak hour: each block group sends 150 cars, spread over
    // destinations in proportion to exp(-0.12 x free-flow minutes), plus 5
    // percent trucks at 2.0 PCE. These numbers are invented for the test.
    let mut cars = vec![0.0; z * z];
    let mut trucks = vec![0.0; z * z];
    for i in 0..z {
        let w: Vec<f64> = (0..z)
            .map(|j| {
                if i == j {
                    0.0
                } else {
                    tm_core::math::exp(-0.12 * ff.time(i, j))
                }
            })
            .collect();
        let sum: f64 = w.iter().sum();
        for j in 0..z {
            cars[i * z + j] = 150.0 * w[j] / sum;
            trucks[i * z + j] = 7.5 * w[j] / sum;
        }
    }
    let mut input = PeriodAssignmentInput::new(
        "AM peak hour (made up)",
        vec![
            VehicleClass {
                name: "car".into(),
                pce: 1.0,
                trips: cars,
            },
            VehicleClass {
                name: "truck".into(),
                pce: 2.0,
                trips: trucks,
            },
        ],
        1.0,
    );
    input.algorithm = Algorithm::BiconjugateFrankWolfe;
    input.max_iterations = 200;
    input.relative_gap = 1e-4;
    let t5 = Instant::now();
    let a = zm.assign(&input).unwrap();
    println!(
        "== assignment: {} iterations in {:.2} s, final relative gap {:.3e}, converged {}",
        a.iterations,
        t5.elapsed().as_secs_f64(),
        a.final_gap,
        a.converged
    );
    let gaps: Vec<String> = a
        .gap_by_iteration
        .iter()
        .map(|(i, g)| format!("{i}:{g:.2e}"))
        .collect();
    println!("   gap by iteration: {}", gaps.join(" "));
    assert!(a.converged);
    let vmt: f64 = net
        .car
        .links
        .iter()
        .zip(&a.links)
        .filter(|(l, _)| l.inside_region)
        .map(|(l, v)| l.length_mi * (v.ab_pce + v.ba_pce))
        .sum();
    let over: usize = a
        .links
        .iter()
        .filter(|v| v.ab_voc > 1.0 || v.ba_voc > 1.0)
        .count();
    let ff_sum: f64 = ff.time_min.iter().sum();
    let cg_sum: f64 = a.congested_skims.time_min.iter().sum();
    println!(
        "   PCE-miles inside the county {vmt:.0}; links over capacity {over}; mean zone-to-zone time {:.2} min free-flow vs {:.2} min congested",
        ff_sum / (z * z) as f64,
        cg_sum / (z * z) as f64
    );
    let mut busiest: Vec<(f64, usize)> = a
        .links
        .iter()
        .enumerate()
        .map(|(i, v)| (v.ab_pce.max(v.ba_pce), i))
        .collect();
    busiest.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)));
    println!("   busiest links (PCE in the heavier direction, v/c):");
    for &(v, i) in busiest.iter().take(8) {
        let l = &net.car.links[i];
        println!(
            "     {:<10} {:<24} {:>6.0} pce, v/c {:.2}",
            l.class.label(),
            l.route_ref.clone().or(l.name.clone()).unwrap_or_default(),
            v,
            a.links[i].ab_voc.max(a.links[i].ba_voc)
        );
    }

    // ------------------------------------------------------ exports
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let vols: Vec<f64> = a.links.iter().map(|v| v.ab_pce + v.ba_pce).collect();
    let gj = car_links_geojson(&net, &[("am_pce_total", &vols)]);
    std::fs::write(out.join("chittenden_car_links.geojson"), &gj).unwrap();
    let csv = car_link_table_csv(&net);
    std::fs::write(out.join("chittenden_car_links.csv"), &csv).unwrap();
    println!(
        "== exports: {} ({:.1} MB GeoJSON, {:.1} MB CSV)",
        out.display(),
        gj.len() as f64 / 1e6,
        csv.len() as f64 / 1e6
    );
}

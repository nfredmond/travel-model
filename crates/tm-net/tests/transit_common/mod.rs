//! Shared loaders for the Coquimbo transit fixtures written by
//! `reference/aequilibrae/transit_fixtures.py` (through
//! `build_fixtures.py --only transit`).

#![allow(dead_code)]

use tm_net::transit::LinkType;
use tm_net::transit::hyperpath::HyperpathEdges;
use tm_parity::Comparison;
use tm_parity::fixtures::Table;

pub const SOURCE: &str = "AequilibraE 1.7.2";
pub const CQ: &str = "coquimbo";

/// Edge types from a text column.
pub fn link_types(t: &Table, col: &str) -> Vec<LinkType> {
    t.text(col)
        .iter()
        .map(|s| LinkType::parse(s).unwrap_or_else(|| panic!("unknown link type '{s}'")))
        .collect()
}

/// Kernel edges from a `kernel/<case>/edges.csv` file: `tail`, `head`,
/// `trav_time`, `freq`, optional `link_type`, and every other column as a
/// numeric skim column.
pub fn kernel_edges(case: &str) -> HyperpathEdges {
    let t = Table::read(&format!("{CQ}/kernel/{case}/edges.csv"));
    let u32s = |c: &str| t.i64(c).into_iter().map(|v| v as u32).collect::<Vec<_>>();
    let columns = t
        .headers
        .iter()
        .filter(|h| !["tail", "head", "trav_time", "freq", "link_type"].contains(&h.as_str()))
        .map(|h| (h.clone(), t.f64(h)))
        .collect();
    HyperpathEdges {
        tail: u32s("tail"),
        head: u32s("head"),
        trav_time: t.f64("trav_time"),
        freq: t.f64("freq"),
        link_type: t.has("link_type").then(|| link_types(&t, "link_type")),
        columns,
    }
}

/// Merge several comparisons into one ledger row: counts and failures add,
/// the largest errors win, the first failure names its part, and the
/// criterion lists every criterion applied with the parts it applied to.
pub fn merge(parts: Vec<(&str, Comparison)>) -> Comparison {
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    for (name, c) in &parts {
        match groups.iter_mut().find(|(k, _)| *k == c.criterion) {
            Some(g) => g.1.push(name),
            None => groups.push((c.criterion.clone(), vec![name])),
        }
    }
    let criterion = if groups.len() == 1 {
        groups[0].0.clone()
    } else {
        groups
            .iter()
            .map(|(k, names)| {
                if names.len() <= 3 {
                    format!("{k} ({})", names.join(", "))
                } else {
                    format!("{k} ({} and {} more)", names[0], names.len() - 1)
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let mut out = Comparison {
        criterion,
        count: 0,
        failures: 0,
        max_abs_err: 0.0,
        max_rel_err: 0.0,
        first_failure: None,
    };
    for (name, c) in parts {
        if !c.passed() {
            eprintln!(
                "{name}: {} of {} outside the criterion; first {:?}",
                c.failures, c.count, c.first_failure
            );
        }
        out.count += c.count;
        out.failures += c.failures;
        out.max_abs_err = out.max_abs_err.max(c.max_abs_err);
        out.max_rel_err = out.max_rel_err.max(c.max_rel_err);
        if out.first_failure.is_none()
            && let Some((i, a, e)) = c.first_failure
        {
            out.first_failure = Some((i, format!("{name}: {a}"), e));
        }
    }
    out
}

// ------------------------------------------------------------ Coquimbo cases

use tm_net::transit::builder::{
    BuilderOptions, ConnectorMethod, Edge, OdNode, PublicTransportTables, RouteLinkRow, RouteRow,
    ScheduleRow, StopRow, TripRow, ZoneInput,
};
use tm_parity::fixtures::read_json;

/// The cases `GRAPH_CASES` in `transit_fixtures.py` builds.
pub const CASES: [&str; 6] = [
    "base_docs",
    "base_default",
    "base_bounded",
    "stations_full",
    "stations_am",
    "stations_seq_quirk",
];

/// Cases with per-destination strategy and label runs.
pub const STRATEGY_CASES: [&str; 3] = ["base_docs", "base_default", "stations_full"];

/// What `case.json` records about a case.
pub struct CaseInfo {
    pub project: String,
    pub start: i64,
    pub end: i64,
    pub demand: String,
    pub skims: Vec<String>,
    pub options: BuilderOptions,
}

pub fn case_info(case: &str) -> CaseInfo {
    let j = read_json(&format!("{CQ}/cases/{case}/case.json"));
    let (start, end) = (j["start"].as_i64().unwrap(), j["end"].as_i64().unwrap());
    let mut o = BuilderOptions::for_period(start, end, 0);
    let b = &j["builder"];
    let flag = |k: &str, d: bool| b.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
    o.with_inner_stop_transfers = flag("with_inner_stop_transfers", false);
    o.with_outer_stop_transfers = flag("with_outer_stop_transfers", false);
    o.with_walking_edges = flag("with_walking_edges", true);
    o.blocking_centroid_flows = flag("blocking_centroid_flows", true);
    if let Some(m) = b.get("connector_method").and_then(|v| v.as_str()) {
        o.connector_method = match m {
            "nearest_neighbour" => ConnectorMethod::NearestNeighbour,
            "overlapping_regions" => ConnectorMethod::OverlappingRegions,
            other => panic!("unknown connector method {other}"),
        };
    }
    if let Some(d) = b.get("distance_upper_bound").and_then(|v| v.as_f64()) {
        o.distance_upper_bound = d;
    }
    CaseInfo {
        project: j["project"].as_str().unwrap().to_string(),
        start,
        end,
        demand: j["demand"].as_str().unwrap().to_string(),
        skims: j["skims"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect(),
        options: o,
    }
}

/// The public transport tables of a project variant (`base` or `stations`).
pub fn tables(variant: &str) -> PublicTransportTables {
    let dir = format!("{CQ}/inputs/{variant}");
    let st = Table::read(&format!("{dir}/stops.csv"));
    let (lon, lat) = (st.f64("lon"), st.f64("lat"));
    let stops = (0..st.len())
        .map(|i| StopRow {
            stop_id: st.text("stop_id")[i].clone(),
            parent_station: st.text("parent_station")[i].clone(),
            lon: lon[i],
            lat: lat[i],
        })
        .collect();
    let rt = Table::read(&format!("{dir}/routes.csv"));
    let routes = rt
        .i64("pattern_id")
        .into_iter()
        .zip(rt.text("shortname"))
        .map(|(p, s)| RouteRow {
            pattern_id: p,
            shortname: Some(s.clone()),
        })
        .collect();
    let rl = Table::read(&format!("{dir}/route_links.csv"));
    let (p, tl, sq) = (rl.i64("pattern_id"), rl.i64("transit_link"), rl.i64("seq"));
    let route_links = (0..rl.len())
        .map(|i| RouteLinkRow {
            pattern_id: p[i],
            transit_link: tl[i],
            seq: sq[i],
            from_stop: rl.text("from_stop")[i].clone(),
            to_stop: rl.text("to_stop")[i].clone(),
        })
        .collect();
    let tr = Table::read(&format!("{dir}/trips.csv"));
    let trips = tr
        .i64("trip_id")
        .into_iter()
        .zip(tr.i64("pattern_id"))
        .map(|(t, p)| TripRow {
            trip_id: t,
            pattern_id: p,
        })
        .collect();
    let ts = Table::read(&format!("{dir}/trips_schedule.csv"));
    let (t, s, a, d) = (
        ts.i64("trip_id"),
        ts.i64("seq"),
        ts.i64("arrival"),
        ts.i64("departure"),
    );
    let trips_schedule = (0..ts.len())
        .map(|i| ScheduleRow {
            trip_id: t[i],
            seq: s[i],
            arrival: a[i],
            departure: d[i],
        })
        .collect();
    PublicTransportTables {
        stops,
        routes,
        route_links,
        trips,
        trips_schedule,
    }
}

/// Zone polygons in the order `zoning.all_zones()` gave them.
pub fn zones(variant: &str) -> Vec<ZoneInput> {
    let t = Table::read(&format!("{CQ}/inputs/{variant}/zones.csv"));
    let (z, p, r) = (t.i64("zone_id"), t.i64("polygon"), t.i64("ring"));
    let (lon, lat) = (t.f64("lon"), t.f64("lat"));
    let mut out: Vec<ZoneInput> = Vec::new();
    for i in 0..t.len() {
        if out.last().is_none_or(|zi| zi.zone_id != z[i]) {
            out.push(ZoneInput {
                zone_id: z[i],
                polygons: Vec::new(),
            });
        }
        let zi = out.last_mut().unwrap();
        let (pi, ri) = (p[i] as usize, r[i] as usize);
        if zi.polygons.len() <= pi {
            zi.polygons.push(Vec::new());
        }
        let poly = &mut zi.polygons[pi];
        if poly.len() <= ri {
            poly.push(Vec::new());
        }
        poly[ri].push((lon[i], lat[i]));
    }
    out
}

/// The reference graph's edges (`graph.edges`).
pub fn reference_edges(case: &str) -> Vec<Edge> {
    let t = Table::read(&format!("{CQ}/cases/{case}/edges.csv"));
    let lt = link_types(&t, "link_type");
    let (id, seg, b, a) = (
        t.i64("link_id"),
        t.i64("line_seg_idx"),
        t.i64("b_node"),
        t.i64("a_node"),
    );
    let (tt, fq, dir) = (t.f64("trav_time"), t.f64("freq"), t.i64("direction"));
    (0..t.len())
        .map(|i| Edge {
            link_id: id[i],
            link_type: lt[i],
            line_id: t.text("line_id")[i].clone(),
            stop_id: t.text("stop_id")[i].clone(),
            line_seg_idx: seg[i],
            b_node: b[i],
            a_node: a[i],
            trav_time: tt[i],
            freq: fq[i],
            o_line_id: t.text("o_line_id")[i].clone(),
            d_line_id: t.text("d_line_id")[i].clone(),
            direction: dir[i] as i8,
        })
        .collect()
}

/// The reference zone-to-node table.
pub fn reference_od(case: &str) -> Vec<OdNode> {
    let t = Table::read(&format!("{CQ}/cases/{case}/od_node_mapping.csv"));
    let taz = t.i64("taz_id");
    let (o, d) = if t.has("o_node_id") {
        (t.i64("o_node_id"), t.i64("d_node_id"))
    } else {
        (t.i64("node_id"), t.i64("node_id"))
    };
    (0..t.len())
        .map(|i| OdNode {
            taz_id: taz[i],
            o_node_id: o[i],
            d_node_id: d[i],
        })
        .collect()
}

/// The reference graph's centroids (origin or od vertices, in order).
pub fn reference_centroids(case: &str) -> Vec<i64> {
    read_json(&format!("{CQ}/cases/{case}/prepared_arrays.json"))["centroids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect()
}

/// The demand matrix of a case, as `demand_matrix` in `transit_fixtures.py` makes it.
pub fn demand(kind: &str, n: usize) -> Vec<f64> {
    let mut m = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..n {
            m[i * n + j] = match kind {
                "ones" => 1.0,
                _ if i == j => 0.0,
                _ => ((i * 7 + j * 13) % 11) as f64 * 0.37,
            };
        }
    }
    m
}

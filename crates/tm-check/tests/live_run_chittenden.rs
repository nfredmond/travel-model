//! Every comparison, through [`tm_check::reality_check`], on a finished model
//! run for Chittenden County, Vermont, with the observed data read from the
//! cache. This is the first time the traffic measures meet real model
//! volumes.
//!
//! Run with
//! `cargo test -p tm-check --test live_run_chittenden -- --ignored --nocapture`.
//! It reads, and downloads nothing:
//!
//! - the run folder `<repo>/.cache/tm-run/gate7/chit-D` (override with the
//!   environment variable `TM_CHECK_RUN_DIR`), and
//! - `<repo>/.cache/tm-data/main/`, which
//!   `cargo test -p tm-data --test live_reality_check -- --ignored` fills.
//!
//! Another region's run can be checked the same way: set
//! `TM_CHECK_COUNTIES` to its five-digit county codes, separated by commas,
//! and `TM_CHECK_CACHE` to the data cache the run was fetched into (for
//! example a Connecticut planning region, whose observed data is coded with
//! the former counties and read through `tm_data::county_change`).
//!
//! The run came from code that is still being corrected, so the numbers
//! printed here test the comparisons; they are not findings about the model.
//!
//! How the run folder maps to [`tm_check::RealityCheckInputs`] is the part
//! another crate can copy: see `read_run` below and the module notes of
//! `tm_check::check`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use tm_check::check::{AcsInputs, LodesInputs, PointInputs, TrafficInputs};
use tm_check::flows::Districts;
use tm_check::model::{ModelRun, ZoneCrosswalk, ZoneMatrix};
use tm_check::report::{Cell, SourceNote};
use tm_check::traffic::{LinkClass, MatchOptions, ModelLink, VolumeBasis};
use tm_check::{RealityCheckInputs, reality_check};
use tm_core::table::{Column, Table};
use tm_data::acs::AcsOptions;
use tm_data::lodes::LodesOptions;
use tm_data::region::LonLat;
use tm_data::{CountyFips, DataSession, NetworkMode, Region, SessionOptions, YearChoice};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn run_dir() -> PathBuf {
    match std::env::var_os("TM_CHECK_RUN_DIR") {
        Some(p) => PathBuf::from(p),
        None => repo_root()
            .join(".cache")
            .join("tm-run")
            .join("gate7")
            .join("chit-D"),
    }
}

/// The run's region: Chittenden County, or the counties in `TM_CHECK_COUNTIES`.
fn region() -> Region {
    match std::env::var("TM_CHECK_COUNTIES") {
        Ok(list) => Region::new(
            format!("Counties {list}"),
            list.split(',')
                .map(|g| CountyFips::from_geoid(g.trim()).unwrap()),
        )
        .unwrap(),
        Err(_) => Region::new(
            "Chittenden County, Vermont",
            [CountyFips::new("50", "007").unwrap()],
        )
        .unwrap(),
    }
}

/// The data cache: `<repo>/.cache/tm-data/main`, or `TM_CHECK_CACHE`.
fn cache_dir() -> PathBuf {
    match std::env::var_os("TM_CHECK_CACHE") {
        Some(p) => PathBuf::from(p),
        None => repo_root().join(".cache").join("tm-data").join("main"),
    }
}

/// Kind of a column to read from a results CSV.
#[derive(Clone, Copy)]
enum Kind {
    Int,
    Float,
    Text,
}

/// Reads the named columns of a results CSV into a table whose index is the
/// first of them.
fn read_table(path: &Path, name: &str, cols: &[(&str, Kind)]) -> Table {
    let mut r = csv::Reader::from_path(path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let head = r.headers().unwrap().clone();
    let pos: Vec<usize> = cols
        .iter()
        .map(|(c, _)| {
            head.iter()
                .position(|h| h == *c)
                .unwrap_or_else(|| panic!("{} has no column {c}", path.display()))
        })
        .collect();
    let mut ints: Vec<Vec<i64>> = vec![Vec::new(); cols.len()];
    let mut floats: Vec<Vec<f64>> = vec![Vec::new(); cols.len()];
    let mut texts: Vec<Vec<Option<String>>> = vec![Vec::new(); cols.len()];
    for (n, rec) in r.records().enumerate() {
        let rec = rec.unwrap();
        for (k, (c, kind)) in cols.iter().enumerate() {
            let v = &rec[pos[k]];
            match kind {
                Kind::Int => ints[k].push(v.parse().unwrap_or_else(|_| {
                    panic!(
                        "{} row {}: {c} is {v:?}, not a whole number",
                        path.display(),
                        n + 2
                    )
                })),
                Kind::Float => floats[k].push(v.parse().unwrap_or_else(|_| {
                    panic!(
                        "{} row {}: {c} is {v:?}, not a number",
                        path.display(),
                        n + 2
                    )
                })),
                Kind::Text => texts[k].push((!v.is_empty()).then(|| v.to_string())),
            }
        }
    }
    assert!(
        matches!(cols[0].1, Kind::Int),
        "the index is a whole number"
    );
    let mut t = Table::new(name, cols[0].0, std::mem::take(&mut ints[0]));
    for (k, (c, kind)) in cols.iter().enumerate().skip(1) {
        let col = match kind {
            Kind::Int => Column::I64(std::mem::take(&mut ints[k])),
            Kind::Float => Column::F64(std::mem::take(&mut floats[k])),
            Kind::Text => Column::Str(std::mem::take(&mut texts[k])),
        };
        t.set(c, col).unwrap();
    }
    t
}

/// The final tables of a run folder, with only the columns the reality
/// check reads.
fn read_run(dir: &Path) -> ModelRun {
    use Kind::*;
    let res = dir.join("results");
    ModelRun {
        households: read_table(
            &res.join("households.csv"),
            "households",
            &[
                ("household_id", Int),
                ("home_zone_id", Int),
                ("auto_ownership", Int),
                ("HHT", Int),
                ("sample_rate", Float),
            ],
        ),
        persons: read_table(
            &res.join("persons.csv"),
            "persons",
            &[
                ("person_id", Int),
                ("household_id", Int),
                ("home_zone_id", Int),
                ("workplace_zone_id", Int),
            ],
        ),
        tours: read_table(
            &res.join("tours.csv"),
            "tours",
            &[
                ("tour_id", Int),
                ("person_id", Int),
                ("household_id", Int),
                ("primary_purpose", Text),
                ("tour_category", Text),
                ("tour_type_num", Int),
                ("tour_mode", Text),
                ("origin", Int),
                ("destination", Int),
                ("number_of_participants", Int),
            ],
        ),
        trips: read_table(
            &res.join("trips.csv"),
            "trips",
            &[
                ("trip_id", Int),
                ("household_id", Int),
                ("tour_id", Int),
                ("trip_mode", Text),
            ],
        ),
    }
}

/// Zone crosswalk and one point for each block group (the zone centroid the
/// run built), from `inputs/zone_crosswalk.csv`.
fn read_zones(dir: &Path) -> (ZoneCrosswalk, BTreeMap<String, LonLat>) {
    let path = dir.join("inputs").join("zone_crosswalk.csv");
    let mut r = csv::Reader::from_path(&path).unwrap();
    let h = r.headers().unwrap().clone();
    let at = |c: &str| h.iter().position(|x| x == c).unwrap();
    let (iz, ig, ix, iy) = (
        at("zone_id"),
        at("geoid"),
        at("centroid_lon"),
        at("centroid_lat"),
    );
    let mut pairs = Vec::new();
    let mut pts = BTreeMap::new();
    for rec in r.records() {
        let rec = rec.unwrap();
        pairs.push((rec[iz].parse::<i64>().unwrap(), rec[ig].to_string()));
        pts.insert(
            rec[ig].to_string(),
            LonLat {
                lon: rec[ix].parse().unwrap(),
                lat: rec[iy].parse().unwrap(),
            },
        );
    }
    (ZoneCrosswalk::new(pairs).unwrap(), pts)
}

/// The run's saved skims (`work/state/skims.bin`): a JSON header line with
/// `zones` and `names`, then one row-major matrix of little-endian f64 for
/// each name.
fn read_matrix(dir: &Path, time: &str, dist: &str) -> ZoneMatrix {
    let b = std::fs::read(dir.join("work").join("state").join("skims.bin")).unwrap();
    let nl = b.iter().position(|c| *c == b'\n').unwrap();
    #[derive(Deserialize)]
    struct Head {
        zones: Vec<i64>,
        names: Vec<String>,
    }
    let h: Head = serde_json::from_slice(&b[..nl]).unwrap();
    let cells = h.zones.len() * h.zones.len();
    let body = &b[nl + 1..];
    assert_eq!(body.len(), h.names.len() * cells * 8, "skims.bin is whole");
    let pick = |want: &str| -> Vec<f64> {
        let k = h
            .names
            .iter()
            .position(|n| n == want)
            .unwrap_or_else(|| panic!("skims.bin has no {want}: {:?}", &h.names[..5]));
        body[k * cells * 8..(k + 1) * cells * 8]
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| f64::from_le_bytes(*c))
            .collect()
    };
    ZoneMatrix::new(
        h.zones.clone(),
        pick(time),
        pick(dist),
        &format!(
            "free-flow drive time and distance ({time}, {dist}) from the run's saved skims; the run folder does not \
             hold the final congested AM time"
        ),
    )
    .unwrap()
}

/// Model links with daily vehicles from `results/link_volumes.csv`, geometry
/// from `results/link_volumes.geojson`, and the connected-network flag from
/// `work/state/network.json` (the results table does not carry it).
fn read_links(dir: &Path) -> (Vec<ModelLink>, usize) {
    #[derive(Deserialize)]
    struct NetLink {
        id: i64,
        core: bool,
    }
    #[derive(Deserialize)]
    struct Car {
        links: Vec<NetLink>,
    }
    #[derive(Deserialize)]
    struct Net {
        car: Car,
    }
    let f = std::fs::File::open(dir.join("work").join("state").join("network.json")).unwrap();
    let net: Net = serde_json::from_reader(std::io::BufReader::new(f)).unwrap();
    let core: BTreeMap<i64, bool> = net.car.links.iter().map(|l| (l.id, l.core)).collect();

    let g: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("results").join("link_volumes.geojson")).unwrap(),
    )
    .unwrap();
    let mut geom: BTreeMap<i64, Vec<LonLat>> = BTreeMap::new();
    for f in g["features"].as_array().unwrap() {
        let id = f["properties"]["link_id"].as_i64().unwrap();
        let pts = f["geometry"]["coordinates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| LonLat {
                lon: c[0].as_f64().unwrap(),
                lat: c[1].as_f64().unwrap(),
            })
            .collect();
        geom.insert(id, pts);
    }

    let path = dir.join("results").join("link_volumes.csv");
    let mut r = csv::Reader::from_path(&path).unwrap();
    let h = r.headers().unwrap().clone();
    let at = |c: &str| h.iter().position(|x| x == c).unwrap();
    let (iid, itw, icl, ihw, iab, iba, iname, iref) = (
        at("link_id"),
        at("two_way"),
        at("class"),
        at("highway"),
        at("daily_ab"),
        at("daily_ba"),
        at("name"),
        at("ref"),
    );
    let mut out = Vec::new();
    let mut no_flag = 0usize;
    for rec in r.records() {
        let rec = rec.unwrap();
        let id: i64 = rec[iid].parse().unwrap();
        let class = match &rec[icl] {
            "freeway" => LinkClass::Freeway,
            "expressway" => LinkClass::Expressway,
            "ramp" => LinkClass::Ramp,
            "arterial" => LinkClass::Arterial,
            "collector" => LinkClass::Collector,
            "local" => LinkClass::Local,
            "connector" => LinkClass::Connector,
            other => panic!("link {id} has class {other:?}"),
        };
        if !core.contains_key(&id) {
            no_flag += 1;
        }
        out.push(ModelLink {
            id,
            class,
            one_way: &rec[itw] != "true",
            geometry: geom.get(&id).cloned().unwrap_or_default(),
            daily_ab: rec[iab].parse().unwrap(),
            // Empty on a one-way link, which carries nothing from B to A.
            daily_ba: if rec[iba].is_empty() {
                0.0
            } else {
                rec[iba].parse().unwrap()
            },
            link_road: rec[ihw].ends_with("_link"),
            assignable: core.get(&id).copied().unwrap_or(true),
            road_ids: tm_roadnet::road_ids(Some(&rec[iref]), Some(&rec[iname])),
        });
    }
    (out, no_flag)
}

fn show(c: &tm_check::Comparison, tables: &[&str]) {
    println!("\n== {} [{}]", c.title, c.key);
    for s in &c.summary {
        println!("   {s}");
    }
    for key in tables {
        let t = c.table(key).unwrap();
        println!("   -- {}", t.title);
        let head: Vec<&str> = t.columns.iter().map(|c| c.key.as_str()).collect();
        println!("      {:<34} {}", "row", head.join(" | "));
        for row in t.rows.iter().take(14) {
            let cells: Vec<String> = row
                .cells
                .iter()
                .map(|c| match c {
                    Cell::Number(v) if v.fract() == 0.0 => format!("{v:.0}"),
                    Cell::Number(v) => format!("{v:.2}"),
                    Cell::Text(_) => "(text)".into(),
                    Cell::Missing(_) => "-".into(),
                })
                .collect();
            println!("      {:<34} {}", row.key, cells.join(" | "));
        }
    }
}

#[test]
#[ignore = "live: reads a finished Chittenden County run and the cached observed data; run with --ignored"]
fn chittenden_run_reality_check_live() {
    let dir = run_dir();
    assert!(
        dir.join("results").join("households.csv").exists(),
        "no finished run at {}",
        dir.display()
    );
    let run = read_run(&dir);
    let (xwalk, pts) = read_zones(&dir);
    let region = region();
    let matrix = read_matrix(&dir, "CAR_FF_TIME", "CAR_FF_DIST");
    let (links, no_flag) = read_links(&dir);
    println!(
        "run {}: {} households rows, {} persons, {} tours, {} trips, {} links ({} with no connected-network flag)",
        dir.display(),
        run.households.len(),
        run.persons.len(),
        run.tours.len(),
        run.trips.len(),
        links.len(),
        no_flag
    );
    assert_eq!(
        no_flag, 0,
        "every link in link_volumes.csv is in network.json"
    );
    // The final tables hold every household (sample_rate 1), so the link
    // volumes stand for all of them.
    let all_households = !run.is_sampled().unwrap();

    let mut opts = SessionOptions::new(cache_dir());
    opts.mode = NetworkMode::Offline;
    let mut s = DataSession::new(opts).unwrap();
    let acs = s
        .acs_tract_tables(
            &region,
            &["B25044", "B08301", "B08303", "B08013"],
            AcsOptions::default(),
        )
        .unwrap();
    let lodes = s.lodes(&region, LodesOptions::default()).unwrap();
    let outbound = s.lodes_outbound(&region, &lodes).unwrap();
    let hpms = s.hpms(&region, YearChoice::Latest).unwrap();
    let ntd = s.ntd(&region, YearChoice::Latest).unwrap();

    let inputs = RealityCheckInputs {
        run: &run,
        crosswalk: &xwalk,
        region: &region,
        acs: AcsInputs {
            b25044: acs.table("B25044"),
            b08301: acs.table("B08301"),
            b08303: acs.table("B08303"),
            b08013: acs.table("B08013"),
        },
        matrix: Some(&matrix),
        lodes: Some(LodesInputs {
            lodes: &lodes,
            outbound: Some(&outbound),
            districts: Districts::Tract,
            points: Some(PointInputs {
                block_groups: &pts,
                source: SourceNote {
                    dataset: "Zone centroids built by the run (inputs/zone_crosswalk.csv), one for each block group"
                        .into(),
                    publisher: "This app, from Census TIGER/Line block groups and blocks".into(),
                    vintage: "as built for the run".into(),
                    detail: "Weighted by people and jobs; used for the model and for LODES alike.".into(),
                },
            }),
        }),
        traffic: Some(TrafficInputs {
            links: &links,
            basis: VolumeBasis {
                periods: ["EA", "AM", "MD", "PM", "EV"].map(String::from).to_vec(),
                hours: 24.0,
                all_households,
            },
            hpms: &hpms,
            options: MatchOptions::default(),
        }),
        ntd: Some(&ntd),
        transit_boardings: None,
    };
    let t0 = std::time::Instant::now();
    let rc = reality_check(&inputs);
    println!("reality check in {:.2} s", t0.elapsed().as_secs_f64());
    for n in &rc.not_run {
        println!("NOT RUN {}: {}", n.key, n.reason);
    }
    assert!(rc.not_run.is_empty(), "every comparison runs on a full run");
    assert_eq!(rc.comparisons.len(), 7);

    show(rc.comparison("vehicles_available").unwrap(), &["region"]);
    show(rc.comparison("commute_mode").unwrap(), &["region"]);
    show(
        rc.comparison("commute_time").unwrap(),
        &["bands", "measures"],
    );
    show(
        rc.comparison("home_to_work_flows").unwrap(),
        &["external", "measures"],
    );
    show(
        rc.comparison("commute_distance").unwrap(),
        &["bands", "measures"],
    );
    show(
        rc.comparison("traffic_volumes").unwrap(),
        &["match_rate", "by_volume", "by_class", "class_check"],
    );
    show(rc.comparison("transit").unwrap(), &["by_class", "agencies"]);

    // ---- Independent checks of what the comparisons report.
    let hh_csv = {
        let mut r = csv::Reader::from_path(dir.join("results").join("households.csv")).unwrap();
        let h = r.headers().unwrap().clone();
        let (iht, iau) = (
            h.iter().position(|x| x == "HHT").unwrap(),
            h.iter().position(|x| x == "auto_ownership").unwrap(),
        );
        let mut v = Vec::new();
        for rec in r.records() {
            let rec = rec.unwrap();
            v.push((rec[iht].to_string(), rec[iau].to_string()));
        }
        v
    };
    let gq = hh_csv.iter().filter(|(t, _)| t == "0").count() as f64;
    let households = hh_csv.len() as f64 - gq;
    let zero = hh_csv.iter().filter(|(t, a)| t != "0" && a == "0").count() as f64;
    let v = rc.comparison("vehicles_available").unwrap();
    let vt = v.table("region").unwrap();
    assert_eq!(vt.value("mean", "model_households"), Some(households));
    assert_eq!(vt.value("0", "model_households"), Some(zero));
    assert!(gq > 0.0, "the run has group quarters rows");
    assert!(
        v.summary
            .iter()
            .any(|s| s.starts_with("Left out of this comparison:")),
        "{:?}",
        v.summary
    );
    // Households in the model and in the ACS agree within 2 percent once
    // group quarters rows are out (the population is fitted to the ACS).
    let acs_hh = vt.value("mean", "acs_households").unwrap();
    assert!(
        (households - acs_hh).abs() / acs_hh < 0.02,
        "model households {households}, ACS {acs_hh}"
    );
    println!(
        "CHECK households: {households} model rows that are households, {gq} group quarters rows left out, ACS {acs_hh}"
    );

    // LODES: the rows of residents' jobs sum to the residence total exactly
    // now that earlier-year files are kept apart.
    let x = rc
        .comparison("home_to_work_flows")
        .unwrap()
        .table("external")
        .unwrap();
    let rac = x.value("residents_all", "lodes_jobs").unwrap();
    let parts: f64 = [
        "residents_work_in",
        "residents_work_out_same_states",
        "residents_work_other_states",
    ]
    .iter()
    .map(|k| x.value(k, "lodes_jobs").unwrap())
    .sum();
    assert_eq!(
        parts, rac,
        "in-region, same-state, and other-state jobs sum to RAC"
    );
    assert_eq!(x.value("residents_unaccounted", "lodes_jobs"), Some(0.0));
    println!(
        "CHECK LODES: {rac} residents' jobs = sum of the three rows; earlier-year jobs kept apart: {:?}",
        x.value("residents_work_other_states_earlier", "lodes_jobs")
    );

    // Traffic: real volumes, finite measures, nothing compared on a ramp
    // that is a freeway, and no section on a link outside the network.
    let tc = rc.comparison("traffic_volumes").unwrap();
    let bv = tc.table("by_volume").unwrap();
    let n = bv.value("all", "count_sections").unwrap();
    assert!(n > 100.0, "{n} count sections compared");
    for col in ["pct_rmse", "correlation", "vmt_difference", "model_vmt"] {
        let val = bv.value("all", col).unwrap();
        assert!(val.is_finite(), "{col} is {val}");
    }
    assert!(
        bv.value("all", "model_vmt").unwrap() > 0.0,
        "the model carries traffic"
    );
    let detail = rc.traffic_detail.as_ref().unwrap();
    let by_link: BTreeMap<i64, &ModelLink> = links.iter().map(|l| (l.id, l)).collect();
    for m in detail.matches.iter().filter(|m| m.model_volume.is_some()) {
        let l = by_link[&m.main_link.unwrap()];
        assert!(
            l.assignable,
            "section {} matched a link outside the network",
            m.objectid
        );
        if m.facility_type == 4 {
            assert!(
                !matches!(l.class, LinkClass::Freeway | LinkClass::Expressway),
                "ramp section {} matched a freeway link",
                m.objectid
            );
        }
    }
    // Independent VMT: sum over compared count sections of AADT x matched miles.
    let count_vmt: f64 = detail
        .count_sections
        .iter()
        .filter(|c| c.compared())
        .map(|c| c.aadt * c.matched_length_mi)
        .sum();
    assert!((bv.value("all", "count_vmt").unwrap() - count_vmt).abs() < 1e-6);

    // Transit: the model's person trips, counted from the CSVs.
    let party: BTreeMap<String, f64> = {
        let mut r = csv::Reader::from_path(dir.join("results").join("tours.csv")).unwrap();
        let h = r.headers().unwrap().clone();
        let (it, ip) = (
            h.iter().position(|x| x == "tour_id").unwrap(),
            h.iter()
                .position(|x| x == "number_of_participants")
                .unwrap(),
        );
        r.records()
            .map(|rec| {
                let rec = rec.unwrap();
                (rec[it].to_string(), rec[ip].parse::<f64>().unwrap())
            })
            .collect()
    };
    let transit_people: f64 = {
        let mut r = csv::Reader::from_path(dir.join("results").join("trips.csv")).unwrap();
        let h = r.headers().unwrap().clone();
        let (it, im) = (
            h.iter().position(|x| x == "tour_id").unwrap(),
            h.iter().position(|x| x == "trip_mode").unwrap(),
        );
        r.records()
            .map(|rec| {
                let rec = rec.unwrap();
                let m = &rec[im];
                let transit = ["WALK_", "DRIVE_"].iter().any(|p| {
                    m.strip_prefix(p)
                        .is_some_and(|s| ["LOC", "EXP", "LRF", "HVY", "COM"].contains(&s))
                });
                if transit { party[&rec[it]] } else { 0.0 }
            })
            .sum()
    };
    let tr = rc.comparison("transit").unwrap();
    assert_eq!(
        tr.table("by_class")
            .unwrap()
            .value("fixed_route", "model_trips"),
        Some(transit_people)
    );

    // The whole result is JSON the app can read, with no NaN in it.
    let json = rc.to_json();
    assert!(!json.contains("NaN"));
    let back: tm_check::RealityCheck = serde_json::from_str(&json).unwrap();
    assert_eq!(back, rc);
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("chittenden_reality_check.json");
    std::fs::write(&out, &json).unwrap();
    println!(
        "\nJSON for the app: {} ({} bytes)",
        out.display(),
        json.len()
    );
    // Same inputs, same JSON.
    assert_eq!(reality_check(&inputs).to_json(), json);
    println!("CHECK: a second run gives identical JSON");
}

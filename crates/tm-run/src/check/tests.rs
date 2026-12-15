//! The wiring of the reality check into a run, on a small constructed run:
//! a hand-built road network, two zones, volumes whose values name their
//! period, class, and link, and final tables of three households.

use super::*;
use tm_check::UNCALIBRATED_LABEL;
use tm_check::report::{Table as CheckTable, Unit};
use tm_data::CountyFips;
use tm_data::geo::RegionShape;
use tm_data::ntd::{NtdAgency, NtdAgencyMatch, NtdMatchRule, NtdServiceRow};
use tm_data::osm::{OsmNetworkData, OsmNode, OsmSource, OsmWay, PbfHeader, compute_coverage};
use tm_roadnet::{BuildOptions, build_network};
use tm_zones::geom::BBox;
use tm_zones::zones::{CentroidMethod, Zone};

const D: f64 = 0.005;

fn pos(r: f64, c: f64) -> LonLat {
    LonLat {
        lon: -73.20 + c * D,
        lat: 44.50 + r * D,
    }
}

/// A square of four two-way streets (OpenStreetMap nodes 1 to 4), a two-way
/// road from node 4 that leaves the county to the west, and a one-way
/// street that leaves node 2, passes node 5, and runs off the edge of the
/// extract at node 6, east of the county. The builder keeps the one-way
/// street's part inside the county as a stub, because traffic that leaves
/// on it could return by the western road. Nothing comes back along the
/// stub itself, so no trip between zones can use it: it lies outside the
/// connected network.
fn toy_network() -> RoadNetwork {
    let node_at = |id: i64, p: LonLat, in_region: bool| OsmNode {
        id,
        version: Some(1),
        lat_e7: (p.lat * 1e7).round() as i32,
        lon_e7: (p.lon * 1e7).round() as i32,
        in_region,
        tags: Default::default(),
    };
    let node = |id: i64, p: LonLat| node_at(id, p, true);
    let way = |id: i64, nodes: &[i64], tags: &[(&str, &str)]| OsmWay {
        id,
        version: Some(1),
        node_ids: nodes.to_vec(),
        tags: tags
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let street = |name: &'static str| [("highway", "residential"), ("name", name)];
    let nodes = vec![
        node(1, pos(0.0, 0.0)),
        node(2, pos(0.0, 1.0)),
        node(3, pos(1.0, 1.0)),
        node(4, pos(1.0, 0.0)),
        node(5, pos(0.0, 2.0)),
        node_at(6, pos(0.0, 6.0), false),
        node(7, pos(1.0, -0.5)),
        node_at(8, pos(1.0, -4.0), false),
    ];
    let ways = vec![
        way(10, &[1, 2], &street("A Street")),
        way(11, &[2, 3], &street("B Street")),
        way(12, &[3, 4], &street("C Street")),
        way(13, &[4, 1], &street("D Street")),
        way(21, &[4, 7, 8], &street("West Road")),
        way(
            20,
            &[2, 5, 6],
            &[
                ("highway", "residential"),
                ("name", "Way Out"),
                ("oneway", "yes"),
            ],
        ),
    ];
    let ring = vec![
        pos(-1.0, -1.0),
        pos(-1.0, 3.0),
        pos(2.0, 3.0),
        pos(2.0, -1.0),
    ];
    let county = RegionShape::new(&[ring], 0.0).unwrap();
    let coverage = compute_coverage(&nodes, &ways, &county);
    let osm = OsmNetworkData {
        source: OsmSource {
            extract_id: "toy".into(),
            extract_name: "toy".into(),
            extract_method: "built by hand".into(),
            pbf_url: String::new(),
            file_url: String::new(),
            data_timestamp_utc: "2026-11-15T00:00:00Z".into(),
            timestamp_method: "fixed".into(),
            header: PbfHeader::default(),
            pbf_size_bytes: 0,
            pbf_sha256: String::new(),
            md5_verified: false,
            retrieved_utc: "2026-11-15T00:00:00Z".into(),
        },
        region_name: "Toy County".into(),
        counties: vec!["50007".into()],
        boundary_year: 2026,
        buffer_m: 5000.0,
        nodes,
        ways,
        missing_node_refs: 0,
        undecodable_tag_elements: 0,
        pbf_passes: 2,
        coverage,
        attribution: tm_data::osm::OSM_ATTRIBUTION.into(),
        license: tm_data::osm::OSM_LICENSE.into(),
    };
    build_network(&osm, Some(&county), &BuildOptions::default())
}

const GEOIDS: [&str; 2] = ["500070001001", "500070002001"];

/// Two zones, with TIGER/Line years no real file has, so a year in the
/// result can only have come from here.
fn toy_zones() -> ZoneSystem {
    let zone = |k: usize, centroid: LonLat| Zone {
        zone_id: k as u32 + 1,
        geoid: GEOIDS[k].into(),
        land_area_m2: 1_000_000,
        water_area_m2: 0,
        polygons: Vec::new(),
        bbox: BBox {
            min_lon: centroid.lon - D,
            min_lat: centroid.lat - D,
            max_lon: centroid.lon + D,
            max_lat: centroid.lat + D,
        },
        internal_point: centroid,
        centroid,
        centroid_method: CentroidMethod::PeopleAndJobs,
        centroid_moved_inside: false,
        blocks: Vec::new(),
    };
    ZoneSystem {
        region_name: "Toy County".into(),
        boundary_year: 2031,
        block_year: 2029,
        jobs_years: vec!["Vermont 2024".into()],
        zones: vec![zone(0, pos(0.1, 0.1)), zone(1, pos(0.9, 0.9))],
        dropped: Vec::new(),
        moved_job_blocks: BTreeMap::new(),
        notices: Vec::new(),
        projection_lat: 44.5,
    }
}

/// Volumes with a value that names its period, class, link, and direction:
/// period p, class c, link l carry (p + 1)(c + 1)(l + 1) vehicles from A to
/// B and half that from B to A on a two-way link.
fn toy_volumes(net: &RoadNetwork) -> Vec<PeriodVolumes> {
    (0..PERIODS.len())
        .map(|p| {
            let v = |back: bool| -> Vec<Vec<f64>> {
                (0..3)
                    .map(|c| {
                        net.car
                            .links
                            .iter()
                            .enumerate()
                            .map(|(l, link)| {
                                let x = ((p + 1) * (c + 1) * (l + 1)) as f64;
                                match (back, link.two_way()) {
                                    (false, _) => x,
                                    (true, true) => x / 2.0,
                                    (true, false) => 0.0,
                                }
                            })
                            .collect()
                    })
                    .collect()
            };
            PeriodVolumes {
                ab: v(false),
                ba: v(true),
                pce: Vec::new(),
            }
        })
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tm-run-check-{name}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn linked_transit_trips_use_the_routed_rows_including_fractional_weights() {
    let dir = scratch("linked-transit");
    std::fs::write(
        dir.join("transit_routes.csv"),
        "period,feed_id,agency_name,class,boardings\nDAY,1,Agency,LOC,9\nAM,1,Agency,LOC,4\n",
    )
    .unwrap();
    assert!(
        read_transit_boardings(&dir)
            .unwrap()
            .unwrap()
            .linked_by_class
            .is_none()
    );
    let file = dir.join("transit_paths.csv");
    let header = "period,path,loaded,linked_trips\n";
    std::fs::write(
        &file,
        format!("{header}AM,DRV_LOC_WLK,true,2\nPM,WLK_LOC_DRV,true,2.5\nAM,WLK_LOC_WLK,false,0\n"),
    )
    .unwrap();
    let b = read_transit_boardings(&dir).unwrap().unwrap();
    assert_eq!(b.class("LOC"), 9.0);
    assert_eq!(b.linked_by_class.unwrap()["LOC"], 4.5);
    for bad in [
        "AM,DRV_LOC_WLK,true,NaN",
        "AM,DRV_LOC_WLK,true,-1",
        "AM,WLK_LOC_WLK,false,1",
        "AM,WLK_BAD_WLK,true,2",
    ] {
        std::fs::write(&file, format!("{header}{bad}\n")).unwrap();
        assert!(read_transit_boardings(&dir).is_err(), "{bad}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The final tables of a three-household run. Household 3 is a person in
/// group quarters; person 22 has no workplace.
fn write_results(dir: &Path) {
    let files = [
        (
            "households.csv",
            "household_id,home_zone_id,income,auto_ownership,HHT,sample_rate,model_status\n\
             1,1,50000,0,1,1,x\n2,1,90000,2,4,1,x\n3,2,0,1,0,1,x\n",
        ),
        (
            "persons.csv",
            "person_id,household_id,age,home_zone_id,workplace_zone_id,model_status\n\
             11,1,40,1,2,x\n21,2,35,1,1,x\n22,2,9,1,-1,x\n31,3,20,2,2,x\n",
        ),
        (
            "tours.csv",
            "tour_id,person_id,tour_type_num,tour_category,number_of_participants,destination,origin,household_id,tour_mode,primary_purpose,model_status\n\
             100,11,1,mandatory,1,2,1,1,WALK_LOC,work,x\n\
             200,21,1,mandatory,1,1,1,2,DRIVEALONEFREE,work,x\n\
             300,31,1,non_mandatory,1,2,2,3,WALK,othdiscr,x\n",
        ),
        (
            "trips.csv",
            "trip_id,person_id,household_id,tour_id,depart,trip_mode,model_status\n\
             1,11,1,100,7,WALK_LOC,x\n2,11,1,100,17,WALK_LOC,x\n\
             3,21,2,200,8,DRIVEALONEFREE,x\n4,21,2,200,16,DRIVEALONEFREE,x\n",
        ),
    ];
    for (name, text) in files {
        std::fs::write(dir.join(name), text).unwrap();
    }
}

fn pack_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1")
}

fn pack_periods() -> Vec<(String, Vec<u32>)> {
    trip_matrix_periods(&pack_dir(), Path::new("no override folder")).unwrap()
}

struct Toy {
    dir: PathBuf,
    zones: ZoneSystem,
    network: RoadNetwork,
    volumes: Vec<PeriodVolumes>,
    am: CarSkims,
}

impl Toy {
    fn new(name: &str) -> Toy {
        let dir = scratch(name);
        write_results(&dir);
        let network = toy_network();
        Toy {
            volumes: toy_volumes(&network),
            zones: toy_zones(),
            network,
            am: CarSkims {
                zone_ids: vec![1, 2],
                time_min: vec![2.0, 7.5, 8.5, 3.0],
                distance_mi: vec![0.5, 3.0, 3.2, 0.6],
            },
            dir,
        }
    }

    fn parts(&self) -> ModelParts<'_> {
        ModelParts {
            zones: &self.zones,
            network: &self.network,
            volumes: &self.volumes,
            periods: PERIODS.map(String::from).to_vec(),
            am: &self.am,
            sample_shares: vec![0.25, 1.0, 1.0],
            iterations_averaged: 2,
            period_hours: Ok(pack_periods()),
            results: &self.dir,
            usable_edge_links: &[],
            coverage: None,
        }
    }
}

impl Drop for Toy {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// The four inputs the check's author asked the run for, and the rest, each
/// traced to where the run holds it.
#[test]
fn the_model_inputs_come_from_what_the_run_holds() {
    let toy = Toy::new("inputs");
    let m = ModelSide::build(&toy.parts()).unwrap();

    // 1. Whether a link can carry assigned traffic: `core` of the network.
    let net = &toy.network.car.links;
    assert_eq!(m.links.len(), net.len());
    assert!(net.iter().any(|l| l.core) && net.iter().any(|l| !l.core));
    let stub = net
        .iter()
        .position(|l| l.name.as_deref() == Some("Way Out"))
        .expect("the street that leaves the county is a link");
    assert!(!net[stub].core, "the stub is outside the connected network");
    assert_eq!(net.iter().filter(|l| !l.core).count(), 1);
    for (l, (link, model)) in net.iter().zip(&m.links).enumerate() {
        assert_eq!(model.id, link.id);
        assert_eq!(model.assignable, link.core, "link {}", link.id);
        assert_eq!(model.one_way, !link.two_way());
        assert_eq!(model.geometry, link.geometry);
        assert_eq!(model.class.label(), link.class.label());
        // Daily vehicles: the averaged volumes over five periods (1 + 2 + 3
        // + 4 + 5 = 15) and three classes (1 + 2 + 3 = 6).
        let want = 15.0 * 6.0 * (l + 1) as f64;
        assert_eq!(model.daily_ab, want, "link {}", link.id);
        assert_eq!(
            model.daily_ba,
            if link.two_way() { want / 2.0 } else { 0.0 },
            "link {}",
            link.id
        );
    }
    assert!(!m.links[stub].assignable);
    assert!(m.links[stub].one_way);

    // 2. The congested AM matrix: the AM car skim the loop ended with.
    assert_eq!(m.matrix.time(1, 2), Some(7.5));
    assert_eq!(m.matrix.time(2, 1), Some(8.5));
    assert_eq!(m.matrix.distance(2, 1), Some(3.2));
    assert!(m.matrix.label.contains("congested"), "{}", m.matrix.label);
    assert!(m.matrix.label.contains("AM"), "{}", m.matrix.label);

    // 3. The TIGER/Line year of the block-group points.
    assert_eq!(m.points_source.vintage, "2031");
    assert!(
        m.points_source.detail.contains("TIGER/Line 2031")
            && m.points_source
                .detail
                .contains("TIGER/Line 2029 block file"),
        "{}",
        m.points_source.detail
    );
    assert_eq!(m.points.len(), 2);
    assert_eq!(m.points[GEOIDS[1]], pos(0.9, 0.9));
    assert_eq!(m.crosswalk.geoid(1), Some(GEOIDS[0]));
    assert_eq!(m.crosswalk.geoid(2), Some(GEOIDS[1]));

    // 4. What the volumes stand for: the five periods, the 24 hours the
    // pack's trip matrices are written for, and every household.
    let basis = m.basis.clone().unwrap();
    assert_eq!(basis.periods, vec!["EA", "AM", "MD", "PM", "EV"]);
    assert_eq!(basis.hours, 24.0);
    assert!(basis.all_households);
    assert_eq!(basis.problem(), None);

    // The final tables, with the columns the check reads.
    assert_eq!(m.run.households.len(), 3);
    assert!(m.run.households.has("HHT") && !m.run.households.has("gqtype"));
    assert!(!m.run.households.has("income"), "only the columns read");
    assert_eq!(
        tm_check::model::ints(&m.run.persons, "workplace_zone_id").unwrap(),
        vec![2, 1, -1, 2]
    );
    assert_eq!(m.run.trips.len(), 4);
    assert!(m.run.trips.has("tour_id") && m.run.tours.has("number_of_participants"));
}

#[test]
fn volumes_must_fit_the_network_and_tables_must_be_there() {
    let mut toy = Toy::new("misfit");
    toy.volumes[2].ab[1].pop();
    let e = ModelSide::build(&toy.parts()).unwrap_err();
    assert!(
        e.contains("MD volumes do not have one value for each"),
        "{e}"
    );
    let toy = Toy::new("no-table");
    std::fs::remove_file(toy.dir.join("trips.csv")).unwrap();
    let e = ModelSide::build(&toy.parts()).unwrap_err();
    assert!(e.contains("trips.csv"), "{e}");
    std::fs::write(toy.dir.join("trips.csv"), "trip_id,household_id\n1,1\n").unwrap();
    let e = ModelSide::build(&toy.parts()).unwrap_err();
    assert!(e.contains("no column trip_mode"), "{e}");
}

/// The periods' clock hours come from the pack, and they are the hours of
/// capacity the assignment gives each period.
#[test]
fn the_pack_gives_each_period_its_clock_hours() {
    let periods = pack_periods();
    let labels: Vec<&str> = periods.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, PERIODS);
    for ((label, hours), capacity) in periods.iter().zip(crate::assign::CAPACITY_HOURS) {
        assert_eq!(hours.len() as f64, capacity, "{label}");
    }
    // EV runs past midnight: 19 to 23, then 0 to 2.
    assert_eq!(periods[4].1, vec![19, 20, 21, 22, 23, 0, 1, 2]);
    assert_eq!(periods[1].1, vec![6, 7, 8, 9]);
    assert!(trip_matrix_periods(Path::new("no pack here"), Path::new("x")).is_err());
}

#[test]
fn the_volume_basis_refuses_part_days_double_counts_and_samples() {
    let periods = pack_periods();
    let all = PERIODS.map(String::from).to_vec();
    let b = volume_basis(&periods, &all, true).unwrap();
    assert_eq!((b.hours, b.problem()), (24.0, None));
    // Without the evening period the volumes cover 16 hours.
    let b = volume_basis(&periods, &all[..4], true).unwrap();
    assert_eq!(b.hours, 16.0);
    assert!(b.problem().unwrap().contains("not a whole day"));
    // An hour two periods share is counted twice: 25 hours, not 24.
    let mut overlap = periods.clone();
    overlap[2].1.insert(0, 9);
    let b = volume_basis(&overlap, &all, true).unwrap();
    assert_eq!(b.hours, 25.0);
    assert!(b.problem().is_some());
    // An overlap beside a gap is still not a whole day.
    overlap[4].1.pop();
    let b = volume_basis(&overlap, &all, true).unwrap();
    assert_eq!(b.hours, 23.0);
    // A period the pack does not define.
    let e = volume_basis(&periods, &["NT".to_string()], true).unwrap_err();
    assert!(e.contains("no hours for the assigned period NT"), "{e}");
    // Volumes from a sample are refused.
    let b = volume_basis(&periods, &all, false).unwrap();
    assert!(b.problem().unwrap().contains("sample of households"));

    assert!(average_is_every_household(&[0.25, 1.0, 1.0], 2));
    assert!(average_is_every_household(&[1.0], 1));
    assert!(!average_is_every_household(&[0.25, 1.0, 1.0], 3));
    assert!(!average_is_every_household(&[0.25], 1));
    assert!(!average_is_every_household(&[], 0));
    assert!(!average_is_every_household(&[1.0], 2));

    // The run's record of a sampled iteration in the average reaches the
    // basis, and so does a pack that cannot be read.
    let toy = Toy::new("basis");
    let mut p = toy.parts();
    p.iterations_averaged = 3;
    let m = ModelSide::build(&p).unwrap();
    assert!(!m.basis.unwrap().all_households);
    let mut p = toy.parts();
    p.period_hours = Err("the pack is not the run's".into());
    let m = ModelSide::build(&p).unwrap();
    assert_eq!(m.basis.unwrap_err(), "the pack is not the run's");
}

fn region() -> Region {
    Region::new(
        "Chittenden County, VT",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap()
}

fn ntd(weekday_boardings: i64) -> NtdRegion {
    NtdRegion {
        report_year: 2025,
        agency_list_year: 2025,
        agencies: vec![NtdAgencyMatch {
            agency: NtdAgency {
                ntd_id: "1".into(),
                name: "City Bus".into(),
                acronym: None,
                city: Some("Burlington".into()),
                state: Some("VT".into()),
                reporter_type: Some("Full Reporter".into()),
                reporting_module: None,
                organization_type: None,
                uza_code: None,
                uza_name: None,
                service_area_sq_miles: None,
                service_area_population: None,
                location: None,
            },
            rule: NtdMatchRule::HeadquartersInRegion,
        }],
        service: vec![NtdServiceRow {
            ntd_id: "1".into(),
            agency: "City Bus".into(),
            report_year: 2025,
            mode: "MB".into(),
            mode_name: None,
            type_of_service: "DO".into(),
            time_period: "Average Typical Weekday".into(),
            upt: Some(weekday_boardings),
            upt_questionable: None,
            days_operated: None,
        }],
        unplaced: Vec::new(),
        service_dataset: "svc".into(),
        agency_dataset: "ag".into(),
    }
}

const NOT_CACHED: &str = "2 file(s) it needs are not in the data cache (the first: a file)";

/// A dataset the cache lacks does not stop the check: the comparisons that
/// need it are listed with the reason, a notice says so, and the comparison
/// whose data is there is made.
#[test]
fn a_missing_dataset_is_listed_as_not_run_and_the_rest_are_compared() {
    let toy = Toy::new("missing");
    let model = ModelSide::build(&toy.parts()).unwrap();
    let observed = Observed {
        ntd: Ok(ntd(50)),
        ..Observed::none(NOT_CACHED)
    };
    let rc = compute(&model, &region(), &observed);
    let made: Vec<&str> = rc.comparisons.iter().map(|c| c.key.as_str()).collect();
    assert_eq!(made, vec!["transit"]);
    let left: Vec<&str> = rc.not_run.iter().map(|n| n.key.as_str()).collect();
    assert_eq!(
        left,
        vec![
            "vehicles_available",
            "commute_mode",
            "commute_time",
            "home_to_work_flows",
            "commute_distance",
            "traffic_volumes",
        ]
    );
    let reason = |key: &str| &rc.not_run.iter().find(|n| n.key == key).unwrap().reason;
    assert_eq!(
        reason("vehicles_available"),
        &format!(
            "The American Community Survey tract tables (B25044, B08301, B08303, B08013) could not be read from the data cache: {NOT_CACHED}."
        )
    );
    assert_eq!(
        reason("traffic_volumes"),
        &format!("HPMS traffic counts could not be read from the data cache: {NOT_CACHED}.")
    );
    assert!(reason("commute_distance").starts_with("LODES home-to-work data could not be read"));

    // One notice for each comparison not made, naming it.
    let notices = gap_notices(&rc, &observed);
    assert_eq!(notices.len(), 6);
    for (n, text) in rc.not_run.iter().zip(&notices) {
        assert!(
            text.contains(&n.title) && text.contains(&n.reason),
            "{text}"
        );
    }

    // The digest: one line for the comparison made, and the six others with
    // their reasons, under the uncalibrated label.
    let d = digest(&rc);
    assert_eq!(d.model_label, UNCALIBRATED_LABEL);
    assert_eq!(d.not_run, rc.not_run);
    assert_eq!(d.comparisons.len(), 1);
    let t = &d.comparisons[0];
    // Two linked transit trips (tour 100) beside 50 boardings.
    assert_eq!(
        (t.model, t.observed, t.difference),
        (Some(2.0), Some(50.0), Some(-48.0))
    );
    assert_eq!(t.observed_source, "NTD (2025)");
    assert!(
        t.line
            .ends_with("Model 2 linked trips, NTD (2025) 50 boardings, difference -48 (model linked trips minus NTD boardings)."),
        "{}",
        t.line
    );
    let text = digest_text(&d);
    assert!(text[0].contains("1 of 7 comparisons made"), "{}", text[0]);
    assert_eq!(text[1], UNCALIBRATED_LABEL);
    assert_eq!(
        text.iter().filter(|l| l.contains("Not compared: ")).count(),
        6
    );

    // With no observed data at all, nothing is compared and nothing stops.
    let rc = compute(&model, &region(), &Observed::none(NOT_CACHED));
    assert!(rc.comparisons.is_empty());
    assert_eq!(rc.not_run.len(), 7);
    assert!(
        rc.not_run[6]
            .reason
            .starts_with("National Transit Database data could not be read")
    );
    // No notice about other states' files when the region's own are missing.
    assert_eq!(gap_notices(&rc, &Observed::none(NOT_CACHED)).len(), 7);

    // HPMS in the cache but no way to say what the volumes stand for: the
    // traffic comparison says that, not that data is missing.
    let mut p = toy.parts();
    p.period_hours = Err("the pack is not the run's".into());
    let model = ModelSide::build(&p).unwrap();
    let observed = Observed {
        hpms: Ok(HpmsRegion { states: Vec::new() }),
        ..Observed::none(NOT_CACHED)
    };
    let rc = compute(&model, &region(), &observed);
    let traffic = rc
        .not_run
        .iter()
        .find(|n| n.key == "traffic_volumes")
        .unwrap();
    assert!(
        traffic
            .reason
            .contains("could not be established (the pack is not the run's)"),
        "{}",
        traffic.reason
    );
}

/// A fault inside the check does not take the run down with it: every
/// comparison is listed as not made, with the fault as the reason.
#[test]
fn a_fault_in_the_check_is_reported_and_does_not_stop_the_run() {
    let whole = RealityCheck {
        model_label: UNCALIBRATED_LABEL.to_string(),
        comparisons: vec![comparison("transit", "Transit", "2025")],
        not_run: Vec::new(),
        unobserved: Vec::new(),
        traffic_detail: None,
        adjustment: None,
    };
    assert_eq!(
        guarded(|| whole.clone()),
        whole,
        "a check that ends is kept"
    );
    // Quiet for this test: the fault would print its message otherwise.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let rc = guarded(|| panic!("row 3 has 5 cells for 6 columns"));
    std::panic::set_hook(hook);
    assert!(rc.comparisons.is_empty());
    let keys: Vec<&str> = rc.not_run.iter().map(|n| n.key.as_str()).collect();
    let all: Vec<&str> = tm_check::check::COMPARISONS.iter().map(|c| c.0).collect();
    assert_eq!(keys, all);
    assert!(
        rc.not_run[5]
            .reason
            .contains("internal error before it could report (row 3 has 5 cells for 6 columns)"),
        "{}",
        rc.not_run[5].reason
    );
    assert_eq!(rc.model_label, UNCALIBRATED_LABEL);
    assert!(!rc.unobserved.is_empty());
    assert_eq!(digest(&rc).not_run.len(), 7);
}

fn comparison(key: &str, title: &str, year: &str) -> Comparison {
    let mut c = Comparison::new(key, title);
    c.sources.push(SourceNote {
        dataset: "d".into(),
        publisher: "p".into(),
        vintage: year.into(),
        detail: "x".into(),
    });
    c
}

#[test]
fn route_examples_use_physical_ids_and_retain_the_agency_identifier() {
    let mut table = CheckTable::new(
        "route_differences",
        "Routes",
        &[("example_link", "Road link", Unit::Text)],
    );
    for (key, id) in [("A395", "300"), ("A044", "123"), ("B", "bad")] {
        table.push(key, key, vec![Cell::Text(id.into())]);
    }
    let names = BTreeMap::from([
        (300, "I 395".to_owned()),
        (123, "Main Street (US 44)".to_owned()),
    ]);
    label_route_examples(&mut table, &names);
    assert_eq!(table.rows[0].label, "A395 · I 395");
    assert_eq!(table.rows[1].label, "A044 · Main Street (US 44)");
    assert_eq!(table.rows[1].key, "A044");
    assert_eq!(table.rows[2].label, "B");
}

/// The digest carries what must be read beside the numbers: that model
/// volumes run low, and the commuting shares across the region boundary.
#[test]
fn the_digest_keeps_the_honesty_statements_beside_the_numbers() {
    let n = Cell::Number;
    let mut traffic = comparison(
        "traffic_volumes",
        "Daily traffic volumes against HPMS counts",
        "2025",
    );
    let mut by_volume = CheckTable::new(
        "by_volume",
        "By volume group",
        &[
            ("count_sections", "n", Unit::Count),
            ("count_vmt", "count", Unit::VehicleMiles),
            ("model_vmt", "model", Unit::VehicleMiles),
            ("vmt_difference", "diff", Unit::PercentDifference),
            ("pct_rmse", "rmse", Unit::Percent),
        ],
    );
    by_volume.push(
        "all",
        "All",
        vec![n(474.0), n(3_042_534.0), n(1_372_660.0), n(-54.88), n(96.3)],
    );
    let mut match_rate = CheckTable::new(
        "match_rate",
        "Match",
        &[("matched_share", "m", Unit::Percent)],
    );
    match_rate.push("all", "All", vec![n(95.83)]);
    traffic.tables = vec![match_rate, by_volume];

    let mut flows = comparison("home_to_work_flows", "Home-to-work flows", "2024");
    let mut external = CheckTable::new(
        "external",
        "Across the boundary",
        &[("lodes_share", "s", Unit::Percent)],
    );
    external.push("residents_work_in", "in", vec![n(79.27)]);
    external.push("jobs_held_by_residents", "held", vec![n(64.79)]);
    // Unaccounted shares and earlier years do not count as same-year flows.
    external.push("residents_work_out_same_states", "same", vec![n(14.0)]);
    external.push("residents_work_other_states", "other", vec![n(6.1)]);
    external.push("residents_work_other_states_earlier", "older", vec![n(2.3)]);
    external.push("jobs_held_same_states", "same", vec![n(30.0)]);
    external.push("jobs_held_other_states", "other", vec![n(4.3)]);
    let mut measures = CheckTable::new(
        "measures",
        "Measures",
        &[
            ("model", "Model", Unit::Ratio),
            ("lodes", "LODES", Unit::Ratio),
        ],
    );
    measures.push("intra_share", "intra", vec![n(10.95), n(8.82)]);
    flows.tables = vec![external, measures];

    let mut transit = comparison("transit", "Transit trips against NTD boardings", "2025");
    let mut by_class = CheckTable::new(
        "by_class",
        "By class",
        &[
            ("model_trips", "m", Unit::Count),
            ("ntd_weekday_boardings", "o", Unit::Count),
            ("ratio", "r", Unit::Ratio),
        ],
    );
    by_class.push(
        "fixed_route",
        "All",
        vec![
            n(18_635.0),
            Cell::Missing("no weekday figures reported".into()),
            Cell::Missing("no boardings".into()),
        ],
    );
    transit.tables = vec![by_class];

    let rc = RealityCheck {
        model_label: UNCALIBRATED_LABEL.to_string(),
        comparisons: vec![flows, traffic, transit],
        not_run: Vec::new(),
        unobserved: Vec::new(),
        traffic_detail: None,
        adjustment: None,
    };
    let d = digest(&rc);
    assert_eq!(d.file, CHECK_FILE);
    let line = |key: &str| d.comparisons.iter().find(|c| c.key == key).unwrap();

    let t = line("traffic_volumes");
    assert_eq!(
        (t.model, t.observed, t.difference),
        (Some(1_372_660.0), Some(3_042_534.0), Some(-54.88))
    );
    assert_eq!(
        t.line,
        "Daily traffic volumes against HPMS counts: vehicle miles a day on the count sections compared. Model 1,372,660, HPMS (2025) 3,042,534, difference -55 percent of the count."
    );
    assert_eq!(
        t.beside,
        vec![
            "474 count sections compared. Percent root mean square error is 96. Of the HPMS sections with a count, 95.8 percent matched a model road.".to_string(),
            VOLUMES_RUN_LOW.to_string(),
        ]
    );
    assert!(VOLUMES_RUN_LOW.contains("trucks, visitors, and through trips"));

    let f = line("home_to_work_flows");
    assert_eq!((f.model, f.observed), (Some(10.95), Some(8.82)));
    assert!((f.difference.unwrap() - 2.13).abs() < 1e-9);
    assert_eq!(
        f.beside,
        vec!["LODES (2024) records 20.1 percent of residents' jobs outside the region in same-year flows. People who live outside hold 34.3 percent of jobs in the region. This comparison covers workplace choices in the resident table. The road model handles trips through boundary stations separately.".to_string()]
    );

    // An observed value that does not exist is said, with its reason, and
    // no difference is made up.
    let tr = line("transit");
    assert_eq!(
        (tr.model, tr.observed, tr.difference),
        (Some(18_635.0), None, None)
    );
    assert!(
        tr.line.contains(
            "NTD (2025) none (no weekday figures reported), difference none (one side has no value)."
        ),
        "{}",
        tr.line
    );

    // No pass or fail wording, no em dash, and it reads back.
    let json = serde_json::to_string_pretty(&d).unwrap();
    for word in ["pass", "fail", "\u{2014}"] {
        assert!(!json.to_lowercase().contains(word), "{word} in the digest");
    }
    assert_eq!(serde_json::from_str::<Digest>(&json).unwrap(), d);
    for text in [DIGEST_ABOUT, VOLUMES_RUN_LOW] {
        assert!(!text.contains('\u{2014}'));
    }
}

#[test]
fn differences_are_signed_and_a_zero_has_no_sign() {
    assert_eq!(signed(0.117, 2), "+0.12");
    assert_eq!(signed(-15.81, 1), "-15.8");
    assert_eq!(signed(-0.04, 1), "0.0");
    assert_eq!(signed(0.0, 0), "0");
    assert_eq!(signed(-10_757.0, 0), "-10,757");
    assert_eq!(number(1_372_660.2, 0), "1,372,660");
}

fn a_digest(lines: usize) -> Digest {
    Digest {
        about: DIGEST_ABOUT.into(),
        file: CHECK_FILE.into(),
        model_label: UNCALIBRATED_LABEL.into(),
        comparisons: Vec::new(),
        not_run: (0..lines)
            .map(|k| NotRun {
                key: format!("k{k}"),
                title: "A title: with \"quotes\"".into(),
                reason: "a reason, with {braces} and [brackets]".into(),
            })
            .collect(),
    }
}

/// The digest goes into summary.json and comes out again as text, and the
/// file with it is exactly what serde_json prints for the summary with that
/// key. Taking it out gives back the bytes the hash covers.
#[test]
fn the_digest_goes_in_and_out_of_the_summary_without_touching_the_rest() {
    let pretty = |v: &serde_json::Value| {
        let mut s = serde_json::to_string_pretty(v).unwrap();
        s.push('\n');
        s
    };
    // Keys before and after "reality_check", nested values that look like
    // its closing lines, and floats that must keep every digit.
    let core = serde_json::json!({
        "model_status": "uncalibrated",
        "program": {"name": "travel-model", "nested": {"a": [1, 2, {"b": []}]}},
        "region": {"name": "A County", "zones": 125},
        "totals": {"x": 0.1 + 0.2, "y": 1.0e-7, "z": 123456789.12345679},
        "seed": 1,
        "empty": {},
    });
    // Only keys that sort before it, and only keys that sort after it.
    let before_only = serde_json::json!({"a": 1, "model_status": {"k": [1]}});
    let after_only = serde_json::json!({"seed": 1, "totals": {"k": [1]}});
    for summary in [&core, &before_only, &after_only] {
        let text = pretty(summary);
        assert_eq!(summary_without_digest(&text), text, "nothing to take out");
        for lines in [0, 1, 3] {
            let d = a_digest(lines);
            let with = summary_with_digest(&text, &d).unwrap();
            let mut whole = summary.clone();
            whole[SUMMARY_KEY] = serde_json::to_value(&d).unwrap();
            assert_eq!(with, pretty(&whole), "as serde_json prints it");
            assert_eq!(summary_without_digest(&with), text, "the hashed bytes");
            // Putting another digest in replaces the first.
            let again = summary_with_digest(&with, &a_digest(2)).unwrap();
            whole[SUMMARY_KEY] = serde_json::to_value(a_digest(2)).unwrap();
            assert_eq!(again, pretty(&whole));
        }
    }
    assert!(summary_with_digest("[1, 2]\n", &a_digest(1)).is_err());
}

#[test]
fn refreshing_an_older_run_keeps_the_original_commute_definition() {
    use serde_json::json;
    let mut summary = json!({"region_facts": {"commute": {
        "lodes_year": "2024", "live_and_work_inside": 16260
    }}});
    assert_eq!(
        CommuteRequest::from_summary(&summary),
        CommuteRequest::Saved(JobType::JT00, 2024)
    );
    summary["lodes"] = json!({
        "employment_job_type": "JT00", "commute_job_type": "JT01",
        "commute_study_states": {"lodes_year": "2021", "job_type": "JT01"}
    });
    assert_eq!(
        CommuteRequest::from_summary(&summary),
        CommuteRequest::Saved(JobType::JT01, 2021)
    );
    summary["lodes"]["commute_study_states"]["lodes_year"] = json!("2021, 2024");
    assert!(matches!(
        CommuteRequest::from_summary(&summary),
        CommuteRequest::Unavailable(_)
    ));
    summary["lodes"]["commute_study_states"]["lodes_year"] = json!("2024");
    summary["lodes"]["commute_job_type"] = json!("JT05");
    assert!(matches!(
        CommuteRequest::from_summary(&summary),
        CommuteRequest::Unavailable(_)
    ));
    assert_eq!(
        CommuteRequest::from_summary(&json!({})),
        CommuteRequest::Current
    );
}

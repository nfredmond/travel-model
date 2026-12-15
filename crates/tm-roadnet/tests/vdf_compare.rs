//! Compares the volume-delay curves used now (MTC's freeway curve, the
//! standard BPR curve elsewhere) with the curve used before (FHWA's updated
//! BPR, exponent 10) on a cached county, with a made-up hour of demand.
//!
//! Run with
//! `cargo test -p tm-roadnet --test vdf_compare -- --ignored --nocapture`
//! after setting `RN_TMOSM`, `RN_COUNTY_ZIP`, `RN_BG_ZIP`, and `RN_GEOID` as
//! for `holdout_speeds.rs`. It reads those files only and writes nothing.
//! The demand is invented for the test: each block group sends the same
//! number of cars, spread over destinations in proportion to
//! exp(-0.12 x free-flow minutes).

use std::path::Path;

use tm_data::geo::RegionShape;
use tm_data::osm::decode_region_file;
use tm_data::tiger::read_tiger_zip;
use tm_roadnet::{
    Algorithm, AreaType, BuildOptions, ConnectorOptions, DirAttrs, FacilityClass, LonLat,
    PeriodAssignmentInput, Polygon, RoadNetwork, VehicleClass, ZoneInput, build_network,
    connect_zones,
};

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| panic!("set {k}"))
}

/// FHWA's updated BPR parameters as the builder applied them before.
fn former(class: FacilityClass, area: AreaType, d: &mut DirAttrs) {
    d.bpr_beta = 10.0;
    d.bpr_alpha = match class {
        FacilityClass::Freeway | FacilityClass::Expressway | FacilityClass::Ramp => 0.20,
        _ if area == AreaType::Rural => 0.20,
        _ => 0.05,
    };
}

#[test]
#[ignore = "analysis on cached county files; needs RN_* environment variables"]
fn volume_delay_before_and_after() {
    let geoid = env("RN_GEOID");
    let osm = decode_region_file(&std::fs::read(env("RN_TMOSM")).unwrap()).unwrap();
    let (_, cf) = read_tiger_zip(Path::new(&env("RN_COUNTY_ZIP")), &|g| g == geoid).unwrap();
    let rings: Vec<Vec<LonLat>> = cf[0].rings.iter().map(|r| r.points.clone()).collect();
    let county = RegionShape::new(&rings, 0.0).unwrap();
    let (_, mut bgs) =
        read_tiger_zip(Path::new(&env("RN_BG_ZIP")), &|g| g.starts_with(&geoid)).unwrap();
    bgs.sort_by(|a, b| a.geoid.cmp(&b.geoid));
    let zones: Vec<ZoneInput> = bgs
        .iter()
        .filter(|f| f.land_area_m2 > 0)
        .map(|f| ZoneInput {
            id: f.geoid.parse().unwrap(),
            centroid: f.internal_point,
            polygon: Some(Polygon::new(
                f.rings.iter().map(|r| r.points.clone()).collect(),
            )),
        })
        .collect();
    let now = build_network(&osm, Some(&county), &BuildOptions::default());
    let mut before: RoadNetwork = now.clone();
    for l in &mut before.car.links {
        former(l.class, l.area_type, &mut l.ab);
        if let Some(ba) = &mut l.ba {
            former(l.class, l.area_type, ba);
        }
    }
    let opts = ConnectorOptions {
        two_connectors_from_km2: 0.0,
        four_connectors_from_km2: 0.0,
    };
    let z = zones.len();
    println!(
        "== {}: {} zones, {} car links",
        osm.region_name,
        z,
        now.car.links.len()
    );
    for per_zone in [150.0, 525.0] {
        for (label, net) in [
            ("exponent 10 (before)", &before),
            ("MTC freeway and standard BPR (now)", &now),
        ] {
            let zm = connect_zones(net, &zones, &opts).unwrap();
            let ff = zm.free_flow_skims().unwrap();
            let mut cars = vec![0.0; z * z];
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
                    cars[i * z + j] = per_zone * w[j] / sum;
                }
            }
            let mut input = PeriodAssignmentInput::new(
                "made-up hour",
                vec![VehicleClass {
                    name: "car".into(),
                    pce: 1.0,
                    trips: cars.clone(),
                }],
                1.0,
            );
            input.algorithm = Algorithm::BiconjugateFrankWolfe;
            input.max_iterations = 200;
            input.relative_gap = 5e-4;
            let a = zm.assign(&input).unwrap();
            let (mut worst, mut worst_vc, mut over) = (0.0f64, 0.0f64, 0usize);
            for (l, v) in net.car.links.iter().zip(&a.links) {
                let r1 = v.ab_time_min / l.ab.time_min.max(1e-5);
                let r2 =
                    l.ba.as_ref()
                        .map_or(0.0, |d| v.ba_time_min / d.time_min.max(1e-5));
                worst = worst.max(r1).max(r2);
                let vc = v.ab_voc.max(v.ba_voc);
                worst_vc = worst_vc.max(vc);
                over += usize::from(vc > 1.0);
            }
            let total: f64 = cars.iter().sum();
            let (mut t_ff, mut t_cg, mut over3) = (0.0, 0.0, 0u64);
            for k in 0..z * z {
                if k / z == k % z {
                    continue;
                }
                t_ff += cars[k] * ff.time_min[k];
                t_cg += cars[k] * a.congested_skims.time_min[k];
                over3 += u64::from(a.congested_skims.time_min[k] > 3.0 * ff.time_min[k]);
            }
            println!(
                "   {per_zone:.0} cars per zone, {label}: {} iterations, gap {:.1e}, converged {}; links over capacity {over}, highest v/c {worst_vc:.2}; largest link time ratio {worst:.1}; mean trip {:.1} min free-flow, {:.1} min loaded; zone pairs over 3 x free-flow {over3}",
                a.iterations,
                a.final_gap,
                a.converged,
                t_ff / total,
                t_cg / total
            );
        }
    }
}

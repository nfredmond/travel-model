//! MTC's curves on the Chittenden County network of a finished run: how many
//! links take each curve, and the morning (AM) travel times on the ten
//! busiest links at that run's final volumes, under today's curves and under
//! MTC's. The volumes are held fixed: this is not a new assignment.
//!
//! Run with
//! `cargo test --release -p tm-roadnet --test mtc_curves_chittenden -- --ignored --nocapture`.
//! It reads `<repo>/.cache/tm-run/r5/chit/work/state/network.json` (the
//! network the run built from `.cache/tm-data/main` and assigned on) and
//! `results/link_volumes.csv` from the same folder, and writes nothing.
//!
//! Volumes in the CSV are vehicles; the curves take passenger car
//! equivalents, which are worked back from the CSV's volume-to-capacity
//! ratio: `voc x hourly capacity x 4` (`tm-run`'s AM capacity factor).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tm_roadnet::defaults::{MtcCurve, mtc_critical_speed_mph, mtc_curve_for};
use tm_roadnet::{RoadNetwork, VolumeDelayCurves, congested_link_times};

const AM_CAPACITY_HOURS: f64 = 4.0;

fn run_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/tm-run/r5/chit")
}

fn f(s: &str) -> f64 {
    if s.is_empty() {
        0.0
    } else {
        s.parse().unwrap()
    }
}

#[test]
#[ignore = "analysis on a finished run's files under .cache"]
fn chittenden_link_counts_and_am_times() {
    let dir = run_dir();
    let text = std::fs::read_to_string(dir.join("work/state/network.json")).unwrap();
    let today: RoadNetwork = serde_json::from_str(&text).unwrap();
    assert!(!today.uses_akcelik(), "the run used the default curves");
    let mut mtc = today.clone();
    mtc.set_volume_delay_curves(VolumeDelayCurves::Mtc);
    let n = today.car.links.len();

    let mut rd = csv::Reader::from_path(dir.join("results/link_volumes.csv")).unwrap();
    let h = rd.headers().unwrap().clone();
    let col = |name: &str| h.iter().position(|c| c == name).unwrap();
    let (id_c, vab, vba, cab, cba, tab, tba, qab, qba) = (
        col("link_id"),
        col("voc_ab_AM"),
        col("voc_ba_AM"),
        col("capacity_vph_ab"),
        col("capacity_vph_ba"),
        col("time_min_ab_AM"),
        col("time_min_ba_AM"),
        col("volume_ab_AM"),
        col("volume_ba_AM"),
    );
    let (mut ab_pce, mut ba_pce) = (vec![0.0; n], vec![0.0; n]);
    let (mut file_ab, mut file_ba) = (vec![f64::NAN; n], vec![f64::NAN; n]);
    let mut veh = vec![0.0; n];
    for r in rd.records() {
        let r = r.unwrap();
        let k = r[id_c].parse::<usize>().unwrap() - 1;
        ab_pce[k] = f(&r[vab]) * f(&r[cab]) * AM_CAPACITY_HOURS;
        ba_pce[k] = f(&r[vba]) * f(&r[cba]) * AM_CAPACITY_HOURS;
        file_ab[k] = f(&r[tab]);
        if !r[tba].is_empty() {
            file_ba[k] = f(&r[tba]);
        }
        veh[k] = f(&r[qab]) + f(&r[qba]);
    }

    // Links by curve under MTC's mapping, by class.
    let mut counts: BTreeMap<(&str, &str), (usize, f64)> = BTreeMap::new();
    let mut slower_than_critical = 0usize;
    for l in &mtc.car.links {
        let curve = match mtc_curve_for(l.class) {
            MtcCurve::FreewayBpr => "MTC freeway BPR",
            MtcCurve::Akcelik => "MTC Akcelik",
            MtcCurve::FixedTime => "fixed time",
        };
        let e = counts.entry((curve, l.class.label())).or_insert((0, 0.0));
        e.0 += 1;
        e.1 += l.length_mi;
        if let Some(crit) = mtc_critical_speed_mph(l.class, l.area_type)
            && mtc_curve_for(l.class) == MtcCurve::Akcelik
        {
            for d in std::iter::once(&l.ab).chain(l.ba.as_ref()) {
                slower_than_critical += usize::from(d.free_flow_mph < crit);
            }
        }
    }
    println!("== Chittenden County, r5 run network: {n} car links");
    let mut by_curve: BTreeMap<&str, (usize, f64)> = BTreeMap::new();
    for ((curve, class), (c, mi)) in &counts {
        println!("   {curve:16} {class:10} {c:6} links {mi:8.1} mi");
        let e = by_curve.entry(curve).or_insert((0, 0.0));
        e.0 += c;
        e.1 += mi;
    }
    for (curve, (c, mi)) in &by_curve {
        println!("   total {curve:16} {c:6} links {mi:8.1} mi");
    }
    println!(
        "   Akcelik link directions whose free-flow speed is below MTC's critical speed: {slower_than_critical}"
    );

    // Today's curves at the run's volumes reproduce the run's own AM times.
    let t_now = congested_link_times(&today, &ab_pce, &ba_pce, AM_CAPACITY_HOURS).unwrap();
    let t_mtc = congested_link_times(&mtc, &ab_pce, &ba_pce, AM_CAPACITY_HOURS).unwrap();
    let mut worst = 0.0f64;
    for k in 0..n {
        for (a, b) in [(t_now.ab_min[k], file_ab[k]), (t_now.ba_min[k], file_ba[k])] {
            if b.is_finite() && b > 0.0 {
                worst = worst.max((a - b).abs() / b);
            }
        }
    }
    println!(
        "   today's curves recomputed from the CSV's v/c reproduce the run's AM times within {worst:.1e} relative"
    );
    assert!(worst < 1e-9);

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| veh[b].total_cmp(&veh[a]).then(a.cmp(&b)));
    let show = |title: &str, picks: &[usize]| {
        println!("   {title}; times in minutes, AB / BA, at the run's final AM volumes");
        println!(
            "   link  class      name                          AM veh  v/c AB / BA      free-flow          today              MTC curves"
        );
        for &k in picks {
            let l = &today.car.links[k];
            let lm = &mtc.car.links[k];
            let ba = l.ba.as_ref();
            let cap = |d: &tm_roadnet::DirAttrs| d.capacity_vph * AM_CAPACITY_HOURS;
            let voc_ab = ab_pce[k] / cap(&l.ab);
            let voc_ba = ba.map_or(f64::NAN, |d| ba_pce[k] / cap(d));
            let pair = |a: f64, b: f64, w: usize| {
                if b.is_finite() {
                    format!("{a:>w$.3} / {b:<w$.3}")
                } else {
                    format!("{a:>w$.3}   {:w$}", "")
                }
            };
            let two = ba.is_some();
            println!(
                "   {:5} {:10} {:28} {:7.0}  {}  {}  {}  {}   ({})",
                l.id,
                l.class.label(),
                format!(
                    "{} {}",
                    l.name.clone().unwrap_or_default(),
                    l.route_ref.clone().unwrap_or_default()
                )
                .chars()
                .take(28)
                .collect::<String>(),
                veh[k],
                pair(voc_ab, voc_ba, 5),
                pair(l.ab.time_min, ba.map_or(f64::NAN, |d| d.time_min), 6),
                pair(
                    t_now.ab_min[k],
                    if two { t_now.ba_min[k] } else { f64::NAN },
                    6
                ),
                pair(
                    t_mtc.ab_min[k],
                    if two { t_mtc.ba_min[k] } else { f64::NAN },
                    6
                ),
                match lm.ab.akcelik {
                    Some(a) => format!(
                        "Akcelik, CAPCLASS {}, CritSpd {} mph, {:.3} mi, {} area, AB free-flow {:.1} mph",
                        a.capclass,
                        a.critical_speed_mph,
                        l.length_mi,
                        l.area_type.label(),
                        l.ab.free_flow_mph
                    ),
                    None => format!(
                        "freeway BPR both ways, {:.3} mi, {} area",
                        l.length_mi,
                        l.area_type.label()
                    ),
                }
            );
        }
    };
    let top: Vec<usize> = order.iter().copied().take(10).collect();
    show("Ten busiest links by AM vehicles (both directions)", &top);
    let top_ak: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&k| mtc.car.links[k].ab.akcelik.is_some())
        .take(10)
        .collect();
    show(
        "Ten busiest links that change to the Akcelik curve",
        &top_ak,
    );

    // AM vehicle-hours (PCE) at the fixed volumes, all links and inside the county.
    let (mut now_all, mut mtc_all, mut now_in, mut mtc_in) = (0.0, 0.0, 0.0, 0.0);
    for (k, l) in today.car.links.iter().enumerate() {
        let a = ab_pce[k] * t_now.ab_min[k] + ba_pce[k] * t_now.ba_min[k];
        let b = ab_pce[k] * t_mtc.ab_min[k] + ba_pce[k] * t_mtc.ba_min[k];
        now_all += a;
        mtc_all += b;
        if l.inside_region {
            now_in += a;
            mtc_in += b;
        }
    }
    // Where the change comes from: by the direction's v/c, and by length.
    let mut bins: BTreeMap<(u8, u8), (usize, f64, f64)> = BTreeMap::new();
    for (k, l) in today.car.links.iter().enumerate() {
        let dirs = [(&l.ab, ab_pce[k], t_now.ab_min[k], t_mtc.ab_min[k])]
            .into_iter()
            .chain(
                l.ba.as_ref()
                    .map(|d| (d, ba_pce[k], t_now.ba_min[k], t_mtc.ba_min[k])),
            );
        for (d, v, a, b) in dirs {
            let x = v / (d.capacity_vph * AM_CAPACITY_HOURS);
            let xb = if x <= 0.5 {
                0
            } else if x <= 1.0 {
                1
            } else if x <= 1.5 {
                2
            } else {
                3
            };
            let lb = if l.length_mi < 0.05 {
                0
            } else if l.length_mi < 0.25 {
                1
            } else {
                2
            };
            let e = bins.entry((xb, lb)).or_insert((0, 0.0, 0.0));
            e.0 += 1;
            e.1 += v * a / 60.0;
            e.2 += v * b / 60.0;
        }
    }
    println!("   AM PCE-hours by direction v/c and link length (today -> MTC curves):");
    let xl = [
        "v/c <= 0.5",
        "0.5 < v/c <= 1",
        "1 < v/c <= 1.5",
        "v/c > 1.5",
    ];
    let ll = ["under 0.05 mi", "0.05 to 0.25 mi", "0.25 mi and over"];
    for ((xb, lb), (c, a, b)) in &bins {
        println!(
            "     {:15} {:16} {c:6} directions  {a:8.0} -> {b:8.0}  ({:+.0})",
            xl[*xb as usize],
            ll[*lb as usize],
            b - a
        );
    }
    println!(
        "   AM PCE-hours at these volumes: today {:.0}, MTC curves {:.0} ({:+.1} percent); inside the county today {:.0}, MTC {:.0} ({:+.1} percent)",
        now_all / 60.0,
        mtc_all / 60.0,
        100.0 * (mtc_all / now_all - 1.0),
        now_in / 60.0,
        mtc_in / 60.0,
        100.0 * (mtc_in / now_in - 1.0)
    );
}

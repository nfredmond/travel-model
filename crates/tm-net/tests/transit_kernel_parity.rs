//! Hyperpath kernel (`HyperpathGenerating`) against AequilibraE 1.7.2 on the
//! networks of AequilibraE's own tests, from the fixtures
//! `export_kernel` in `reference/aequilibrae/transit_fixtures.py` writes:
//! Spiess and Florian's paper network (13 stops and line vertices, one
//! origin-destination pair, twice: 1e-6 s and 10 s dwell) and Bell's grid
//! networks (10 by 10 and 20 by 20, random times and frequencies, ten
//! pairs, all-pairs skims).
//!
//! Criteria, stated in `tm_parity::tolerances` before the port:
//! `HYPERPATH_VOLUMES` (edge volumes within 1e-9 relative) and
//! `HYPERPATH_LABELS` (labels and skims within 1e-12 relative).

mod transit_common;

use tm_net::transit::hyperpath::HyperpathGenerating;
use tm_parity::fixtures::Table;
use tm_parity::ledger::check;
use tm_parity::{compare_f64, tolerances};
use transit_common::{CQ, SOURCE, kernel_edges, merge};

fn skim_parts(
    result: &tm_net::transit::hyperpath::HyperpathSkims,
    file: &str,
) -> Vec<(String, Vec<f64>, Vec<f64>)> {
    let t = Table::read(file);
    let mut names: Vec<String> = t
        .headers
        .iter()
        .filter(|h| *h != "origin" && *h != "destination")
        .cloned()
        .collect();
    names.sort();
    let mut ours = result.names.clone();
    ours.sort();
    assert_eq!(ours, names, "skim cores differ");
    // Matrix index order: the fixture writes origins and destinations in index order.
    let idx: Vec<i64> = t.i64("origin");
    let n = result.index.len();
    assert_eq!(idx.len(), n * n);
    for (k, o) in result.index.iter().enumerate() {
        assert_eq!(idx[k * n], *o, "skim index order");
    }
    names
        .into_iter()
        .map(|name| {
            let a = result.core(&name).expect("core").to_vec();
            let e = t.f64(&name);
            (name, a, e)
        })
        .collect()
}

#[test]
fn sf_paper_network() {
    for case in ["sf_paper", "sf_paper_dwell10"] {
        let edges = kernel_edges(case);
        let n2i: Vec<i64> = (0..16).collect();
        let centroids = [0i64, 12];

        // hp.run(origin=0, destination=12, volume=1.0)
        let hp = HyperpathGenerating::new(&edges, &[], &centroids, &centroids, &n2i).unwrap();
        let r = hp.assign(&[0], &[12], &[1.0]).unwrap();
        let vol_e = Table::read(&format!("{CQ}/kernel/{case}/volumes.csv")).f64("volume");
        let lab_e = Table::read(&format!("{CQ}/kernel/{case}/labels.csv")).f64("u");
        let vol = compare_f64(&r.volume, &vol_e, tolerances::HYPERPATH_VOLUMES);
        let lab = compare_f64(
            r.labels.as_ref().expect("one demand entry returns labels"),
            &lab_e,
            tolerances::HYPERPATH_LABELS,
        );

        // Skims: boardings, alightings, transfers, waiting time, in-vehicle time.
        let hp = HyperpathGenerating::new(
            &edges,
            &[
                "boardings",
                "alightings",
                "transfers",
                "waiting_time",
                "in_vehicle_trav_time",
            ],
            &centroids,
            &centroids,
            &n2i,
        )
        .unwrap();
        let rs = hp.assign(&[0], &[12], &[1.0]).unwrap();
        let skims = rs.skims.as_ref().expect("skims");
        let parts = skim_parts(skims, &format!("{CQ}/kernel/{case}/skims.csv"));
        let mut cmp = Vec::new();
        for (name, a, e) in &parts {
            cmp.push((
                name.as_str(),
                compare_f64(a, e, tolerances::HYPERPATH_LABELS),
            ));
        }
        let svol_e = Table::read(&format!("{CQ}/kernel/{case}/skim_run_volumes.csv")).f64("volume");
        let svol = compare_f64(&rs.volume, &svol_e, tolerances::HYPERPATH_VOLUMES);

        check(
            SOURCE,
            "Hyperpath edge volumes",
            &format!("Spiess and Florian paper network ({case}), 1 pair"),
            &merge(vec![("run", vol), ("skim run", svol)]),
            "",
        );
        cmp.insert(0, ("labels", lab));
        check(
            SOURCE,
            "Hyperpath labels and skims",
            &format!("Spiess and Florian paper network ({case}), 1 pair"),
            &merge(cmp),
            "labels u_i of all 16 vertices; skims of 5 cores and the travel time",
        );
    }
}

#[test]
fn bell_networks() {
    for case in ["bell_10", "bell_20"] {
        let edges = kernel_edges(case);
        let n = if case == "bell_10" { 100 } else { 400 };
        let nodes: Vec<i64> = (0..n).collect();
        let d = Table::read(&format!("{CQ}/kernel/{case}/demand.csv"));
        let hp =
            HyperpathGenerating::new(&edges, &["trav_time", "delay_base"], &nodes, &nodes, &nodes)
                .unwrap();
        let r = hp
            .assign(&d.i64("origin"), &d.i64("destination"), &d.f64("demand"))
            .unwrap();
        let vol_e = Table::read(&format!("{CQ}/kernel/{case}/volumes.csv")).f64("volume");
        check(
            SOURCE,
            "Hyperpath edge volumes",
            &format!("Bell's grid network ({case}), 10 pairs"),
            &compare_f64(&r.volume, &vol_e, tolerances::HYPERPATH_VOLUMES),
            "",
        );
        let parts = skim_parts(
            r.skims.as_ref().expect("skims"),
            &format!("{CQ}/kernel/{case}/skims.csv"),
        );
        let cmp = parts
            .iter()
            .map(|(name, a, e)| {
                (
                    name.as_str(),
                    compare_f64(a, e, tolerances::HYPERPATH_LABELS),
                )
            })
            .collect();
        check(
            SOURCE,
            "Hyperpath labels and skims",
            &format!("Bell's grid network ({case}), all pairs"),
            &merge(cmp),
            "travel time and a column skim (delay_base) for every pair",
        );
    }
}

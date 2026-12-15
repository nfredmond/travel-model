//! Synthesis on constructed data: PUMS-like records, ACS-like tables, and
//! group quarters counts built in the test, with controls tabulated from a
//! known population so every control can be met.

use std::collections::BTreeMap;
use std::path::PathBuf;

use tm_core::rng::RandomState;
use tm_data::acs::{AcsColumn, AcsData, AcsRow, AcsSource, AcsTable, AcsValue};
use tm_data::pl94::{GroupQuarters2020, GroupQuartersRow};
use tm_data::puma::TractPuma;
use tm_data::pums::{PumsKind, PumsState, read_pums_csv};
use tm_data::{StateFips, Vintage};
use tm_synth::controls::{self, ControlInputs, ControlSpec, Controls, Incidence, Level, ZoneInfo};
use tm_synth::recode::GqType;
use tm_synth::seed::{Seed, UnitKind, build_seed};
use tm_synth::synth::income_group;
use tm_synth::{CsvOptions, Reconcile, SynthOptions, Synthesis, synthesize};

const ZONES: [&str; 5] = [
    "500070001001",
    "500070001002",
    "500070002001",
    "500070003001",
    "500070003002",
];

fn tract_puma() -> TractPuma {
    TractPuma {
        puma_vintage: 2020,
        tract_to_puma: [
            ("50007000100".to_string(), "00100".to_string()),
            ("50007000200".to_string(), "00100".to_string()),
            ("50007000300".to_string(), "00200".to_string()),
        ]
        .into(),
    }
}

/// PUMS-like files: 300 households per PUMA and 25 college dormitory
/// residents in PUMA 00100, with household sizes from 1 to `1 + extra` (4
/// gives the sizes 1 to 5 most tests use; 8 gives households of up to 9
/// persons).
fn pums_sized(extra: u64) -> Vec<PumsState> {
    let mut rng = RandomState::new(42);
    let mut h = String::from("RT,SERIALNO,PUMA,ADJINC,WGTP,NP,TYPEHUGQ,HHT,HINCP,VEH,TEN\n");
    let mut p = String::from(
        "RT,SERIALNO,PUMA,SPORDER,ADJINC,PWGTP,AGEP,SEX,ESR,SCHG,WKHP,WKWN,MIL,PINCP\n",
    );
    let mut n = 0;
    for puma in ["00100", "00200"] {
        for _ in 0..300 {
            n += 1;
            let serial = format!("2024HU{n:07}");
            let size = 1 + rng.random_interval(extra) as usize;
            let hht = match size {
                1 => [4, 6][rng.random_interval(1) as usize],
                _ => [1, 1, 2, 3, 5, 7][rng.random_interval(5) as usize],
            };
            let inc = (rng.random_sample() * 250_000.0) as i64 - 5_000;
            let w = 5 + rng.random_interval(30);
            h.push_str(&format!(
                "H,{serial},{puma},1015250,{w},{size},1,{hht},{inc},{},{}\n",
                rng.random_interval(3),
                1 + rng.random_interval(3)
            ));
            for s in 1..=size {
                let age = if s <= 2 {
                    18 + rng.random_interval(70)
                } else {
                    rng.random_interval(25)
                };
                let esr = if age < 16 {
                    String::new()
                } else {
                    ["1", "1", "2", "3", "6", "4"][rng.random_interval(5) as usize].to_string()
                };
                let schg = if (5..=18).contains(&age) {
                    "05".to_string()
                } else if (18..=24).contains(&age) && rng.random_sample() < 0.5 {
                    "15".to_string()
                } else {
                    String::new()
                };
                p.push_str(&format!(
                    "P,{serial},{puma},{s},1015250,{w},{age},{},{esr},{schg},40,50,4,1000\n",
                    1 + rng.random_interval(1)
                ));
            }
        }
    }
    for k in 0..25 {
        let serial = format!("2024GQ{k:07}");
        h.push_str(&format!("H,{serial},00100,1015250,0,1,3,,,,\n"));
        p.push_str(&format!(
            "P,{serial},00100,1,1015250,{},{},1,6,15,,,4,500\n",
            10 + k,
            18 + k % 5
        ));
    }
    let vt = StateFips::new("50").unwrap();
    let v = Vintage::span(2020, 2024);
    vec![PumsState {
        households: read_pums_csv(h.as_bytes(), "h", PumsKind::Household, vt.clone(), v).unwrap(),
        persons: read_pums_csv(p.as_bytes(), "p", PumsKind::Person, vt, v).unwrap(),
    }]
}

fn seed_of() -> Seed {
    seed_sized(4)
}

fn seed_sized(extra: u64) -> Seed {
    let pumas = [
        ("50".to_string(), "00100".to_string()),
        ("50".to_string(), "00200".to_string()),
    ]
    .into();
    build_seed(&pums_sized(extra), &pumas, true).unwrap()
}

/// Tabulates ACS-like tables from a population: zone -> list of seed units.
fn tabulate(
    seed: &Seed,
    pop: &BTreeMap<&str, Vec<usize>>,
) -> (AcsData, AcsData, GroupQuarters2020) {
    let mut t: BTreeMap<&str, BTreeMap<String, Vec<i64>>> = BTreeMap::new();
    let mut tract_w: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let mut gq = GroupQuarters2020::default();
    let lower = controls::B19001_LOWER;
    for (z, units) in pop {
        let mut b11001 = vec![0i64; 9];
        let mut b11016 = vec![0i64; 16];
        let mut b19001 = vec![0i64; 17];
        let mut b01001 = vec![0i64; 49];
        let mut college = 0;
        for &u in units {
            let unit = &seed.units[u];
            let ps = seed.persons_of(unit);
            for pr in ps {
                b01001[0] += 1;
                let bins = [
                    0, 5, 10, 15, 18, 20, 21, 22, 25, 30, 35, 40, 45, 50, 55, 60, 62, 65, 67, 70,
                    75, 80, 85,
                ];
                let k = bins.iter().rposition(|&b| pr.age >= b).unwrap();
                let base = if pr.sex == 1 { 2 } else { 26 };
                b01001[base + k] += 1;
                b01001[base - 1] += 1;
            }
            if let UnitKind::GroupQuarters(_) = unit.kind {
                college += 1;
                continue;
            }
            b11001[0] += 1;
            match unit.hht {
                1 => b11001[2] += 1,
                2 => {
                    b11001[3] += 1;
                    b11001[4] += 1
                }
                3 => {
                    b11001[3] += 1;
                    b11001[5] += 1
                }
                4 | 6 => {
                    b11001[6] += 1;
                    b11001[7] += 1
                }
                _ => {
                    b11001[6] += 1;
                    b11001[8] += 1
                }
            }
            b11016[0] += 1;
            let s = (unit.size as usize).min(7);
            if (1..=3).contains(&unit.hht) {
                b11016[1] += 1;
                b11016[s] += 1; // _003 is size 2 -> index 2
            } else {
                b11016[8] += 1;
                b11016[8 + s] += 1; // _010 is size 1 -> index 9
            }
            b19001[0] += 1;
            let k = lower.iter().rposition(|&b| unit.income_acs >= b).unwrap();
            b19001[1 + k] += 1;
            let tw = tract_w.entry(z[..11].to_string()).or_insert(vec![0; 5]);
            tw[0] += 1;
            tw[1 + (unit.workers_at_work as usize).min(3)] += 1;
        }
        b11001[1] = b11001[2] + b11001[3];
        let pop_total = b01001[0];
        gq.block_groups.insert(
            z.to_string(),
            GroupQuartersRow {
                geoid: z.to_string(),
                total_population: pop_total + 7,
                gq_total: college + 7,
                institutional: 7,
                correctional: 0,
                juvenile: 0,
                nursing: 7,
                other_institutional: 0,
                noninstitutional: college,
                college,
                military: 0,
                other_noninstitutional: 0,
            },
        );
        // B01001 counts institutional residents too: add 7 people aged 85+.
        b01001[0] += 7;
        b01001[1] += 7;
        b01001[24] += 7;
        let e = t.entry("B11001").or_default();
        e.insert(z.to_string(), b11001);
        t.entry("B11016").or_default().insert(z.to_string(), b11016);
        t.entry("B19001").or_default().insert(z.to_string(), b19001);
        t.entry("B01001").or_default().insert(z.to_string(), b01001);
    }
    let v = Vintage::span(2020, 2024);
    let mk = |id: &str, rows: Vec<(String, Vec<i64>)>| AcsTable {
        table_id: id.into(),
        title: id.into(),
        universe: "test".into(),
        vintage: v,
        columns: (1..=rows[0].1.len())
            .map(|k| AcsColumn {
                id: format!("{id}_{k:03}"),
                label: String::new(),
                indent: 0,
            })
            .collect(),
        rows: {
            let mut r: Vec<AcsRow> = rows
                .into_iter()
                .map(|(g, vals)| AcsRow {
                    geo_id: g,
                    moes: vec![AcsValue::Int(1); vals.len()],
                    estimates: vals.into_iter().map(AcsValue::Int).collect(),
                })
                .collect();
            r.sort_by(|a, b| a.geo_id.cmp(&b.geo_id));
            r
        },
        obtained_by: "test".into(),
    };
    let bg = AcsData {
        vintage: v,
        source: AcsSource::SummaryFile,
        tables: t
            .into_iter()
            .map(|(id, m)| {
                mk(
                    id,
                    m.into_iter()
                        .map(|(g, vals)| (format!("1500000US{g}"), vals))
                        .collect(),
                )
            })
            .collect(),
    };
    let tr = AcsData {
        vintage: v,
        source: AcsSource::SummaryFile,
        tables: vec![mk(
            "B08202",
            tract_w
                .into_iter()
                .map(|(g, vals)| (format!("1400000US{g}"), vals))
                .collect(),
        )],
    };
    (bg, tr, gq)
}

/// A known population: each zone draws from its PUMA's records.
fn truth(seed: &Seed) -> BTreeMap<&'static str, Vec<usize>> {
    let mut rng = RandomState::new(7);
    let mut out = BTreeMap::new();
    for (zi, z) in ZONES.iter().enumerate() {
        let puma = if z.starts_with("50007000300") {
            "00200"
        } else {
            "00100"
        };
        let mut v = Vec::new();
        for (u, unit) in seed.units.iter().enumerate() {
            if unit.puma != puma {
                continue;
            }
            match unit.kind {
                UnitKind::Household => {
                    for _ in 0..rng.random_interval(2 + zi as u64 % 2) {
                        v.push(u);
                    }
                }
                // Dormitory residents only in the first zone.
                UnitKind::GroupQuarters(_) => {
                    if zi == 0 {
                        v.push(u);
                    }
                }
            }
        }
        out.insert(*z, v);
    }
    out
}

fn setup() -> (Seed, tm_synth::Controls) {
    let seed = seed_of();
    let pop = truth(&seed);
    let (bg, tr, gq) = tabulate(&seed, &pop);
    let c = controls_from(&seed, &bg, &tr, &gq, Reconcile::default());
    (seed, c)
}

fn controls_from(
    seed: &Seed,
    bg: &AcsData,
    tr: &AcsData,
    gq: &GroupQuarters2020,
    reconcile: Reconcile,
) -> tm_synth::Controls {
    let zones: Vec<String> = ZONES.iter().map(|s| s.to_string()).collect();
    let breaks = controls::income_breaks(&[30_000.0, 60_000.0, 100_000.0], 313.689 / 172.2);
    controls::build_controls(&ControlInputs {
        zones: &zones,
        acs: bg,
        acs_tracts: Some(tr),
        group_quarters: Some(gq),
        include_gq: true,
        tract_puma: &tract_puma(),
        income_breaks_acs: &breaks,
        seed,
        reconcile,
    })
    .unwrap()
}

/// One 2024 dollar in year-2000 dollars (CPI-U 172.2 / 313.689).
const TO_2000: f64 = 172.2 / 313.689;

fn run(seed: &Seed, c: &tm_synth::Controls, s: u32) -> Synthesis {
    synthesize(
        seed,
        c,
        &SynthOptions {
            seed: s,
            income_factor_to_2000: Some(TO_2000),
            ..SynthOptions::default()
        },
    )
    .unwrap()
}

#[test]
fn controls_from_tables() {
    let (seed, c) = setup();
    assert_eq!(c.zones.len(), 5);
    assert_eq!(c.zones[3].puma, "00200");
    // Workers are tract controls because B08202 had no block-group rows.
    let w = c.spec_index("hh_workers_1").unwrap();
    assert_eq!(c.specs[w].level, Level::Tract);
    assert_eq!(c.tract_targets.len(), 3);
    // Age controls exclude the 7 institutional residents of each zone.
    let pop = truth(&seed);
    let persons: usize = pop[ZONES[0]]
        .iter()
        .map(|&u| seed.units[u].size as usize)
        .sum();
    let ages: f64 = [
        "age_00_04",
        "age_05_19",
        "age_20_44",
        "age_45_64",
        "age_65_plus",
    ]
    .iter()
    .map(|n| c.zone_targets[0][c.spec_index(n).unwrap()])
    .sum();
    assert!((ages - persons as f64).abs() < 1e-6, "{ages} vs {persons}");
    assert_eq!(c.zone_targets[0][c.spec_index("gq_college").unwrap()], 25.0);
    // The 7 institutional residents of each zone are nursing facility
    // residents, and the tables count them as aged 85 and over: taking them
    // from ages 65 and over leaves every age control equal to the people of
    // that age in the known population. Taking them from all ages in
    // proportion, as an earlier version did, would not.
    for (zi, z) in ZONES.iter().enumerate() {
        for (name, lo, hi) in [
            ("age_00_04", 0, 4),
            ("age_05_19", 5, 19),
            ("age_20_44", 20, 44),
            ("age_45_64", 45, 64),
            ("age_65_plus", 65, 200),
        ] {
            let want = pop[z]
                .iter()
                .flat_map(|&u| seed.persons_of(&seed.units[u]))
                .filter(|p| (lo..=hi).contains(&p.age))
                .count() as f64;
            let got = c.zone_targets[zi][c.spec_index(name).unwrap()];
            assert!((got - want).abs() < 1e-6, "{z} {name}: {got} vs {want}");
        }
    }
    // The same residents counted as "other institutional" come from all
    // ages in proportion, so fewer come from 65 and over.
    let (bg, tr, mut gq_other) = tabulate(&seed, &pop);
    for r in gq_other.block_groups.values_mut() {
        r.other_institutional = r.nursing;
        r.nursing = 0;
    }
    let c2 = controls_from(&seed, &bg, &tr, &gq_other, Reconcile::default());
    let k65 = c.spec_index("age_65_plus").unwrap();
    assert!(c2.zone_targets[0][k65] > c.zone_targets[0][k65] + 1.0);
    // The planner is told what was taken from where.
    let note = c
        .notices
        .iter()
        .find(|n| n.message.contains("nursing facility residents"))
        .expect("a notice about residents left out");
    assert!(
        note.message
            .contains("35 nursing facility residents from ages 65 and over"),
        "{}",
        note.message
    );
    assert!(
        note.message.contains("this program's assumption"),
        "{}",
        note.message
    );
    // Every size class B11016 has is a control, and none is open-ended
    // below 7.
    for n in [
        "hh_size_1",
        "hh_size_2",
        "hh_size_3",
        "hh_size_4",
        "hh_size_5",
        "hh_size_6",
        "hh_size_7_plus",
    ] {
        assert!(c.spec_index(n).is_some(), "{n}");
    }
    assert!(c.spec_index("hh_size_4_plus").is_none());
    // These tables agree with each other, so nothing is adjusted and the
    // planner is told so at the info level.
    assert_eq!(c.reconciliation.len(), 1);
    assert_eq!(c.reconciliation[0].county, "50007");
    assert_eq!(c.reconciliation[0].tilt, 0.0);
    assert_eq!(
        c.reconciliation[0].published,
        c.reconciliation[0].controlled
    );
    assert!(c.references.iter().any(|r| r.name == "persons_published"));
    assert!(!c.references.iter().any(|r| r.name.starts_with("hh_size_")));
    // Bad zones are refused.
    let bad = ["500079999001".to_string()];
    let gq = GroupQuarters2020::default();
    let (bg, tr, _) = tabulate(&seed, &pop);
    let e = controls::build_controls(&ControlInputs {
        zones: &bad,
        acs: &bg,
        acs_tracts: Some(&tr),
        group_quarters: Some(&gq),
        include_gq: true,
        tract_puma: &tract_puma(),
        income_breaks_acs: &[],
        seed: &seed,
        reconcile: Reconcile::default(),
    });
    assert!(e.is_err());
    // A tract is not a zone, and the message says so plainly.
    let tract = ["50007000100".to_string()];
    let e = controls::build_controls(&ControlInputs {
        zones: &tract,
        acs: &bg,
        acs_tracts: Some(&tr),
        group_quarters: Some(&gq),
        include_gq: true,
        tract_puma: &tract_puma(),
        income_breaks_acs: &[],
        seed: &seed,
        reconcile: Reconcile::default(),
    })
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("must be census block groups") && e.contains("tract zones are not supported"),
        "{e}"
    );
}

#[test]
fn group_quarters_scaled_by_tract_to_acs() {
    let seed = seed_of();
    let pop = truth(&seed);
    let (bg, mut tr, gq) = tabulate(&seed, &pop);
    // 2020 Census: tract 000100 has 25 + 7 + 7 = 39 group quarters
    // residents; the ACS says 78, so its counts double. Tract 000300 has
    // 7 + 7 = 14 and the ACS says 7, so they halve (it has no college
    // residents, so nothing changes there).
    let v = Vintage::span(2020, 2024);
    let row = |g: &str, n: i64| AcsRow {
        geo_id: format!("1400000US{g}"),
        estimates: vec![AcsValue::Int(n)],
        moes: vec![AcsValue::Int(1)],
    };
    tr.tables.push(AcsTable {
        table_id: "B26001".into(),
        title: "Group quarters population".into(),
        universe: "Population in group quarters".into(),
        vintage: v,
        columns: vec![AcsColumn {
            id: "B26001_001".into(),
            label: "Total".into(),
            indent: 0,
        }],
        rows: vec![
            row("50007000100", 78),
            row("50007000200", 7),
            row("50007000300", 7),
        ],
        obtained_by: "test".into(),
    });
    let c = controls_from(&seed, &bg, &tr, &gq, Reconcile::default());
    let col = c.spec_index("gq_college").unwrap();
    assert_eq!(c.zone_targets[0][col], 50.0);
    assert!(c.specs[col].source.contains("B26001"));
    let note = c
        .notices
        .iter()
        .find(|n| n.message.contains("scaled in each tract"))
        .expect("a notice about the scaling");
    // Ratios of exactly 2.0 and 0.5 are inside the bounds: nothing is held.
    assert!(note.message.contains("0 of 3 tracts"), "{}", note.message);
    assert!(
        note.message.contains("tract 50007000100 from 25 to 50"),
        "{}",
        note.message
    );
    let s = run(&seed, &c, 5);
    assert_eq!(s.zone_totals[0].gq_persons, 50);

    // An ACS tract estimate ten times the 2020 Census count is held to 2.0,
    // and one of zero to 0.5; the notice names the tract and both ratios.
    let b = tr
        .tables
        .iter_mut()
        .find(|t| t.table_id == "B26001")
        .unwrap();
    b.rows = vec![
        row("50007000100", 390),
        row("50007000200", 7),
        row("50007000300", 0),
    ];
    let c = controls_from(&seed, &bg, &tr, &gq, Reconcile::default());
    assert_eq!(c.zone_targets[0][col], 50.0, "held at 2.0, not 250");
    let note = c
        .notices
        .iter()
        .find(|n| n.message.contains("scaled in each tract"))
        .unwrap();
    assert!(note.message.contains("2 of 3 tracts"), "{}", note.message);
    assert!(
        note.message.contains("ratio 2.00, held from 10.00"),
        "{}",
        note.message
    );
    assert!(
        note.message.contains("this program's judgment"),
        "{}",
        note.message
    );
    // The institutional residents the age controls leave out are scaled by
    // the same held ratios: 7 x 2.0 in each of the first tract's two zones,
    // 7 x 1.0 in the second tract's zone, 7 x 0.5 in each of the third's two.
    let left_out = c
        .notices
        .iter()
        .find(|n| n.message.contains("nursing facility residents"))
        .unwrap();
    assert!(
        left_out.message.contains("42 nursing facility residents"),
        "{}",
        left_out.message
    );
    assert!(
        left_out.message.contains("same tract ratios"),
        "{}",
        left_out.message
    );
}

#[test]
fn zone_totals_exact_and_controls_fit() {
    let (seed, c) = setup();
    let s = run(&seed, &c, 1);
    let hh = c.spec_index("households").unwrap();
    let col = c.spec_index("gq_college").unwrap();
    for (zi, z) in c.zones.iter().enumerate() {
        let t = &s.zone_totals[zi];
        assert_eq!(t.geoid, z.geoid);
        assert_eq!(
            t.households as f64,
            c.zone_targets[zi][hh].round(),
            "zone {}",
            z.geoid
        );
        assert_eq!(
            t.gq_persons as f64, c.zone_targets[zi][col],
            "zone {}",
            z.geoid
        );
        assert_eq!(t.model_households, t.households + t.gq_persons);
    }
    // Every household's zone and persons line up.
    let mut n_persons = 0;
    for h in &s.households {
        assert_eq!(h.first_person, n_persons);
        for p in &s.persons[h.first_person..h.first_person + h.persons as usize] {
            assert_eq!(p.household_id, h.hhid);
        }
        n_persons += h.persons as usize;
    }
    assert_eq!(n_persons, s.persons.len());
    // The controls are feasible, so the fit is close. Block-group controls
    // are in every zone's balance. Worker controls are fitted in the tract
    // balance only and are not carried into the zone balance, so they drift
    // more: here the smallest class, 100 households with 3 or more workers,
    // comes out at 105.
    println!("{}", s.fit.to_text());
    for f in &s.fit.controls {
        let limit = if f.level == "tract" { 6.0 } else { 2.0 };
        assert!(
            f.region_percent.abs() < limit,
            "{}: region {:.2} percent",
            f.name,
            f.region_percent
        );
    }
    for n in ["hh_workers_0", "hh_workers_1", "hh_workers_2"] {
        assert!(s.fit.control(n).unwrap().region_percent.abs() < 2.0, "{n}");
    }
    let f = s.fit.control("households").unwrap();
    assert_eq!(f.areas_exact, 5);
    assert_eq!(f.rmse, 0.0);
    let ages = s.fit.control("persons_total").unwrap();
    assert!(ages.percent_rmse < 5.0, "{ages:?}");
    assert!(s.fit.balancing.iter().all(|b| b.runs > 0));
    // Group quarters records are one-person units with HHT 0.
    let gq: Vec<_> = s.households.iter().filter(|h| h.gqtype == 1).collect();
    assert_eq!(gq.len(), 25);
    assert!(
        gq.iter()
            .all(|h| h.hht == 0 && h.persons == 1 && h.vehicles.is_none())
    );
    assert!(gq.iter().all(|h| h.zone_index == 0));
}

#[test]
fn same_seed_same_tables_different_seed_different() {
    let (seed, c) = setup();
    let a = run(&seed, &c, 11);
    let b = run(&seed, &c, 11);
    assert_eq!(a, b);
    let d = run(&seed, &c, 12);
    assert_ne!(a.households, d.households);
    // Zone totals of households stay exact under any seed.
    for (x, y) in a.zone_totals.iter().zip(&d.zone_totals) {
        assert_eq!(x.households, y.households);
        assert_eq!(x.gq_persons, y.gq_persons);
    }
}

fn out_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tm-synth-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn csv_files_read_by_the_model() {
    use tm_abm::config::Config;
    use tm_abm::inputs::InputReader;
    use tm_core::table::{Column, Table};

    let (seed, c) = setup();
    let s = run(&seed, &c, 3);
    let dir = out_dir("csv");
    tm_synth::write_all(&s, &dir, CsvOptions::default()).unwrap();
    let pack = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/mtc-tm1/configs");
    let config = Config::open(&[pack]).unwrap();
    let reader = InputReader::new(&config, std::slice::from_ref(&dir)).unwrap();
    // Land use as the reader leaves it: zero-based zone_id, original TAZ kept.
    let mut lu = Table::new("land_use", "zone_id", (0..5).collect());
    lu.set("_original_zone_id", Column::I64((1..=5).collect()))
        .unwrap();
    let lookup = move |n: &str| (n == "land_use").then(|| lu.clone());
    let (hh, _) = reader.read("households", &lookup).unwrap();
    let (pp, _) = reader.read("persons", &lookup).unwrap();
    assert_eq!(hh.len(), s.households.len());
    assert_eq!(pp.len(), s.persons.len());
    assert_eq!(
        hh.column_names(),
        [
            "home_zone_id",
            "income",
            "hhsize",
            "HHT",
            "auto_ownership",
            "num_workers"
        ]
    );
    let zone = hh.column("home_zone_id").unwrap().to_i64().unwrap();
    let want: Vec<i64> = s.households.iter().map(|h| h.zone_index as i64).collect();
    assert_eq!(zone, want);
    assert_eq!(
        pp.column_names(),
        [
            "household_id",
            "age",
            "PNUM",
            "sex",
            "pemploy",
            "pstudent",
            "ptype"
        ]
    );
    let text = std::fs::read_to_string(dir.join("zone_totals.csv")).unwrap();
    assert_eq!(text.lines().count(), 6);
    let fit = std::fs::read_to_string(dir.join("fit_report.csv")).unwrap();
    assert!(fit.lines().count() > 20);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// Known records in, known rows out.

/// Three households and one dormitory resident, written by hand. File order
/// is scrambled on purpose: rows come out by serial number and persons by
/// SPORDER.
fn known_seed() -> Seed {
    const H: &str = "RT,SERIALNO,PUMA,ADJINC,WGTP,NP,TYPEHUGQ,HHT,HINCP,VEH,TEN\n\
        H,2024HU0000003,00100,1015250,30,3,1,3,-2000,1,3\n\
        H,2024HU0000001,00100,1015250,10,1,1,6,30000,0,3\n\
        H,2024GQ0000004,00100,1015250,0,1,3,,,,\n\
        H,2024HU0000002,00100,1015250,20,2,1,1,100000,2,1\n";
    const P: &str = "RT,SERIALNO,PUMA,SPORDER,ADJINC,PWGTP,AGEP,SEX,ESR,SCHG,WKHP,WKWN,MIL,PINCP\n\
        P,2024HU0000002,00100,2,1015250,21,38,2,2,,20,52,4,30000\n\
        P,2024HU0000002,00100,1,1015250,20,40,1,1,,40,50,4,70000\n\
        P,2024HU0000001,00100,1,1015250,10,70,2,6,,,,4,30000\n\
        P,2024GQ0000004,00100,1,1015250,12,19,1,6,15,,,4,3000\n\
        P,2024HU0000003,00100,3,1015250,33,4,2,,,,,,\n\
        P,2024HU0000003,00100,1,1015250,30,35,2,3,,,,4,-2000\n\
        P,2024HU0000003,00100,2,1015250,31,16,1,6,13,,,,0\n";
    let vt = StateFips::new("50").unwrap();
    let v = Vintage::span(2020, 2024);
    let states = vec![PumsState {
        households: read_pums_csv(H.as_bytes(), "h", PumsKind::Household, vt.clone(), v).unwrap(),
        persons: read_pums_csv(P.as_bytes(), "p", PumsKind::Person, vt, v).unwrap(),
    }];
    build_seed(
        &states,
        &[("50".to_string(), "00100".to_string())].into(),
        true,
    )
    .unwrap()
}

fn spec(name: &str, importance: f64, incidence: Incidence) -> ControlSpec {
    ControlSpec {
        name: name.into(),
        label: name.into(),
        level: Level::BlockGroup,
        importance,
        incidence,
        source: "test".into(),
    }
}

/// Controls written by hand: block-group controls only, all in PUMA 00100.
fn hand_controls(specs: Vec<ControlSpec>, zones: &[&str], targets: Vec<Vec<f64>>) -> Controls {
    Controls {
        specs,
        zones: zones
            .iter()
            .enumerate()
            .map(|(i, g)| ZoneInfo {
                index: i,
                geoid: g.to_string(),
                tract: g[..11].to_string(),
                state: g[..2].to_string(),
                puma: "00100".into(),
            })
            .collect(),
        zone_targets: targets,
        tract_targets: BTreeMap::new(),
        households: 0,
        acs_release: "2020 to 2024".into(),
        notices: Vec::new(),
        references: Vec::new(),
        reconciliation: Vec::new(),
    }
}

fn options(seed: u32) -> SynthOptions {
    SynthOptions {
        seed,
        income_factor_to_2000: Some(TO_2000),
        ..SynthOptions::default()
    }
}

/// Every value the model reads, for records whose answers are worked out by
/// hand. Incomes: HINCP x ADJINC (1.01525) gives 2024 dollars, times 172.2 /
/// 313.689 gives year-2000 dollars: 30,000 becomes 30,457.50 and 16,719.69;
/// 100,000 becomes 101,525 and 55,732.29; -2,000 becomes -2,030.50 and
/// -1,114.65; the dormitory resident's PINCP of 3,000 becomes 3,045.75 and
/// 1,671.97.
#[test]
fn known_records_give_the_rows_the_model_reads() {
    let seed = known_seed();
    let c = hand_controls(
        vec![
            spec("households", 1e7, Incidence::Households),
            spec("gq_college", 1e7, Incidence::GroupQuarters(GqType::College)),
            spec(
                "hh_size_1",
                1e5,
                Incidence::HouseholdSize { min: 1, max: 1 },
            ),
            spec(
                "hh_size_2",
                1e5,
                Incidence::HouseholdSize { min: 2, max: 2 },
            ),
            spec(
                "hh_size_3",
                1e5,
                Incidence::HouseholdSize { min: 3, max: 3 },
            ),
        ],
        &["500070001001"],
        vec![vec![3.0, 1.0, 1.0, 1.0, 1.0]],
    );
    let s = synthesize(&seed, &c, &options(9)).unwrap();
    let mut hh = Vec::new();
    tm_synth::output::write_households(&s, CsvOptions::default(), &mut hh).unwrap();
    let mut pp = Vec::new();
    tm_synth::output::write_persons(&s, &mut pp).unwrap();
    // HHID, TAZ, income (2000 dollars), PERSONS, HHT, VEHICL, workers, then
    // the extra columns. The second household has two employed persons, one
    // of them not at work in the reference week: workers is 2.
    assert_eq!(
        String::from_utf8(hh).unwrap(),
        "HHID,TAZ,income,PERSONS,HHT,VEHICL,workers,SERIALNO,PUMA,zone_geoid,gqtype,income_acs,TEN\n\
         1,1,1672,1,0,-9,0,2024GQ0000004,5000100,500070001001,1,3046,-9\n\
         2,1,16720,1,6,0,0,2024HU0000001,5000100,500070001001,0,30458,3\n\
         3,1,55732,2,1,2,2,2024HU0000002,5000100,500070001001,0,101525,1\n\
         4,1,-1115,3,3,1,0,2024HU0000003,5000100,500070001001,0,-2031,3\n"
    );
    // PERID starts at 5, one above the last household ID. PNUM follows
    // SPORDER, not file order. Codes: a dormitory student of 19 (pemploy 3,
    // pstudent 2, ptype 3); a retired woman of 70 (3, 3, 5); a full-time
    // worker (1, 3, 1) and a part-time worker with a job but not at work
    // (2, 3, 2); an unemployed adult (3, 3, 4), a high school student of 16
    // (3, 1, 6), and a child of 4 not in school (4, 3, 8).
    assert_eq!(
        String::from_utf8(pp).unwrap(),
        "PERID,household_id,age,PNUM,sex,pemploy,pstudent,ptype,SPORDER,ESR,SCHG,WKHP,WKWN\n\
         5,1,19,1,1,3,2,3,1,6,15,-9,-9\n\
         6,2,70,1,2,3,3,5,1,6,-9,-9,-9\n\
         7,3,40,1,1,1,3,1,1,1,-9,40,50\n\
         8,3,38,2,2,2,3,2,2,2,-9,20,52\n\
         9,4,35,1,2,3,3,4,1,3,-9,-9,-9\n\
         10,4,16,2,1,3,1,6,2,6,13,-9,-9\n\
         11,4,4,3,2,4,3,8,3,-9,-9,-9,-9\n"
    );
    // Zone totals: incomes 16,720 and -1,115 are in the lowest group and
    // 55,732 in the second; the dormitory resident is not a household.
    let t = &s.zone_totals[0];
    assert_eq!(
        (
            t.households,
            t.household_persons,
            t.gq_persons,
            t.model_households,
            t.persons
        ),
        (3, 6, 1, 4, 7)
    );
    assert_eq!(
        (t.income_q1, t.income_q2, t.income_q3, t.income_q4),
        (2, 1, 0, 0)
    );
    assert_eq!(
        (
            t.age_0_4,
            t.age_5_19,
            t.age_20_44,
            t.age_45_64,
            t.age_65_plus
        ),
        (1, 2, 3, 0, 1)
    );
    assert_eq!(
        (
            t.employed,
            t.full_time_workers,
            t.part_time_workers,
            t.university_students
        ),
        (2, 1, 1, 1)
    );
    // The model's workers column equals its count of workers by pemploy.
    for h in &s.households {
        let n = s.persons[h.first_person..h.first_person + h.persons as usize]
            .iter()
            .filter(|p| p.pemploy == 1 || p.pemploy == 2)
            .count() as u32;
        assert_eq!(h.workers, n, "{}", h.serialno);
    }
}

/// The model's `income_segment` is `pd.cut` on thousands with bins 30, 60,
/// 100, closed on the right: 30,000 is in the first group.
#[test]
fn income_groups_include_their_upper_break() {
    assert_eq!(income_group(-5_000), 1);
    assert_eq!(income_group(0), 1);
    assert_eq!(income_group(30_000), 1);
    assert_eq!(income_group(30_001), 2);
    assert_eq!(income_group(60_000), 2);
    assert_eq!(income_group(60_001), 3);
    assert_eq!(income_group(100_000), 3);
    assert_eq!(income_group(100_001), 4);
}

#[test]
fn person_ids_start_after_the_last_household_id() {
    let (seed, c) = setup();
    let s = run(&seed, &c, 4);
    let last = s.households.len() as u64;
    assert!(last > 100);
    assert_eq!(s.households.last().unwrap().hhid, last);
    for (i, p) in s.persons.iter().enumerate() {
        assert_eq!(p.perid, last + 1 + i as u64);
    }
    let household_ids: std::collections::BTreeSet<u64> =
        s.households.iter().map(|h| h.hhid).collect();
    assert!(s.persons.iter().all(|p| !household_ids.contains(&p.perid)));
    // The same holds in the file the model reads.
    let mut pp = Vec::new();
    tm_synth::output::write_persons(&s, &mut pp).unwrap();
    let text = String::from_utf8(pp).unwrap();
    let first = text.lines().nth(1).unwrap();
    assert!(first.starts_with(&format!("{},1,", last + 1)), "{first}");
}

#[test]
fn the_income_factor_has_no_default() {
    let (seed, c) = setup();
    let e = synthesize(&seed, &c, &SynthOptions::default())
        .unwrap_err()
        .to_string();
    assert!(e.contains("is not set"), "{e}");
    // The factor the wrong way round (2000 dollars to 2024 dollars) is
    // refused, as is anything that is not a positive number.
    for bad in [313.689 / 172.2, 0.0, -0.5, f64::NAN, f64::INFINITY] {
        let o = SynthOptions {
            income_factor_to_2000: Some(bad),
            ..SynthOptions::default()
        };
        let e = synthesize(&seed, &c, &o).unwrap_err().to_string();
        assert!(e.contains("at most 1"), "{bad}: {e}");
    }
    assert!(synthesize(&seed, &c, &options(1)).is_ok());
}

/// A record's weight may reach 30 times its share of its PUMA's households,
/// once, not 30 times again at each level below the PUMA.
#[test]
fn the_expansion_cap_does_not_compound_from_level_to_level() {
    // One PUMA with two records: A, one person, weight 99; B, two persons,
    // weight 1. Zone 1 wants 50 two-person households and zone 2 wants 50
    // one-person households.
    const H: &str = "RT,SERIALNO,PUMA,ADJINC,WGTP,NP,TYPEHUGQ,HHT,HINCP,VEH,TEN\n\
        H,2024HU0000001,00100,1015250,99,1,1,6,30000,0,3\n\
        H,2024HU0000002,00100,1015250,1,2,1,1,100000,2,1\n";
    const P: &str = "RT,SERIALNO,PUMA,SPORDER,ADJINC,PWGTP,AGEP,SEX,ESR,SCHG,WKHP,WKWN,MIL,PINCP\n\
        P,2024HU0000001,00100,1,1015250,99,70,2,6,,,,4,30000\n\
        P,2024HU0000002,00100,1,1015250,1,40,1,1,,40,50,4,70000\n\
        P,2024HU0000002,00100,2,1015250,1,38,2,1,,40,50,4,30000\n";
    let vt = StateFips::new("50").unwrap();
    let v = Vintage::span(2020, 2024);
    let states = vec![PumsState {
        households: read_pums_csv(H.as_bytes(), "h", PumsKind::Household, vt.clone(), v).unwrap(),
        persons: read_pums_csv(P.as_bytes(), "p", PumsKind::Person, vt, v).unwrap(),
    }];
    let seed = build_seed(
        &states,
        &[("50".to_string(), "00100".to_string())].into(),
        true,
    )
    .unwrap();
    let c = hand_controls(
        vec![
            spec("households", 1e7, Incidence::Households),
            spec(
                "hh_size_1",
                1e5,
                Incidence::HouseholdSize { min: 1, max: 1 },
            ),
            spec(
                "hh_size_2",
                1e5,
                Incidence::HouseholdSize { min: 2, max: 2 },
            ),
        ],
        &["500070001001", "500070001002"],
        vec![vec![50.0, 0.0, 50.0], vec![50.0, 50.0, 0.0]],
    );
    let s = synthesize(&seed, &c, &options(3)).unwrap();
    assert_eq!(s.households.len(), 100);
    let b = s
        .households
        .iter()
        .filter(|h| h.serialno == "2024HU0000002")
        .count();
    // B's share of the PUMA's 100 households is 1, so it may appear 30
    // times at most. Capped afresh in the zone, it filled all 50 places
    // zone 1 wanted.
    assert!(b <= 30, "record B appears {b} times");
    // It is still used well beyond its share where the controls ask.
    assert!(b >= 10, "record B appears {b} times");
    assert!(
        s.notices.iter().any(|n| n
            .message
            .contains("No record may weigh more than 30 times its share")),
        "{:?}",
        s.notices
    );
}

#[test]
fn fit_report_shows_every_size_class_and_the_published_population() {
    let (seed, c) = setup();
    let s = run(&seed, &c, 2);
    for n in [
        "hh_size_1",
        "hh_size_2",
        "hh_size_3",
        "hh_size_4",
        "hh_size_5",
        "hh_size_6",
        "hh_size_7_plus",
        "persons_total",
        "persons_published",
    ] {
        assert!(s.fit.control(n).is_some(), "{n}");
    }
    assert!(s.fit.control("hh_size_4_plus").is_none());
    let csv = s.fit.to_csv();
    assert!(csv.contains("\nhh_size_7_plus,") && csv.contains("\npersons_published,"));
    // The planner is told the cap on how far a record may be used beyond
    // its survey weight. (No record here is entitled to 10 households, so
    // no ratio is reported; the known-records tests cover the ratio.)
    assert!(s.stats.max_copy_ratio.is_finite());
    let n = s
        .notices
        .iter()
        .find(|n| n.message.starts_with("Seed use:"))
        .unwrap();
    assert!(
        n.message
            .contains("No record may weigh more than 30 times its share"),
        "{}",
        n.message
    );
}

/// The ratio of copies to survey-weight share, on numbers small enough to
/// work by hand: record A (weight 99) is entitled to 99 of 100 households
/// and gets 85, a ratio of 0.86; record B (weight 1) is entitled to 1 and
/// is not reported because rounding alone moves so small a share.
#[test]
fn use_beyond_survey_weight_is_reported() {
    const H: &str = "RT,SERIALNO,PUMA,ADJINC,WGTP,NP,TYPEHUGQ,HHT,HINCP,VEH,TEN\n\
        H,2024HU0000001,00100,1015250,99,1,1,6,30000,0,3\n\
        H,2024HU0000002,00100,1015250,1,2,1,1,100000,2,1\n";
    const P: &str = "RT,SERIALNO,PUMA,SPORDER,ADJINC,PWGTP,AGEP,SEX,ESR,SCHG,WKHP,WKWN,MIL,PINCP\n\
        P,2024HU0000001,00100,1,1015250,99,70,2,6,,,,4,30000\n\
        P,2024HU0000002,00100,1,1015250,1,40,1,1,,40,50,4,70000\n\
        P,2024HU0000002,00100,2,1015250,1,38,2,1,,40,50,4,30000\n";
    let vt = StateFips::new("50").unwrap();
    let v = Vintage::span(2020, 2024);
    let states = vec![PumsState {
        households: read_pums_csv(H.as_bytes(), "h", PumsKind::Household, vt.clone(), v).unwrap(),
        persons: read_pums_csv(P.as_bytes(), "p", PumsKind::Person, vt, v).unwrap(),
    }];
    let seed = build_seed(
        &states,
        &[("50".to_string(), "00100".to_string())].into(),
        true,
    )
    .unwrap();
    let c = hand_controls(
        vec![
            spec("households", 1e7, Incidence::Households),
            spec(
                "hh_size_1",
                1e5,
                Incidence::HouseholdSize { min: 1, max: 1 },
            ),
            spec(
                "hh_size_2",
                1e5,
                Incidence::HouseholdSize { min: 2, max: 2 },
            ),
        ],
        &["500070001001", "500070001002"],
        vec![vec![50.0, 0.0, 50.0], vec![50.0, 50.0, 0.0]],
    );
    let s = synthesize(&seed, &c, &options(3)).unwrap();
    let a = s
        .households
        .iter()
        .filter(|h| h.serialno == "2024HU0000001")
        .count() as f64;
    assert_eq!(s.stats.max_copy_ratio_serial, "2024HU0000001");
    assert_eq!(s.stats.max_copy_ratio_copies as f64, a);
    assert!(
        (s.stats.max_copy_ratio - a / 99.0).abs() < 1e-12,
        "{}",
        s.stats.max_copy_ratio
    );
    assert_eq!(s.stats.records_over_three_times_weight, 0);
    let n = s
        .notices
        .iter()
        .find(|n| n.message.starts_with("Seed use:"))
        .unwrap();
    assert!(n.message.contains("Against survey weight"), "{}", n.message);
}

/// Multiplies every B01001 cell by `factor`, as if the table's person
/// weights ran higher than the household weights.
fn inflate_persons(bg: &mut AcsData, factor: f64) {
    let t = bg
        .tables
        .iter_mut()
        .find(|t| t.table_id == "B01001")
        .unwrap();
    for r in &mut t.rows {
        for e in &mut r.estimates {
            if let AcsValue::Int(v) = e {
                *v = (*v as f64 * factor).round() as i64;
            }
        }
    }
}

/// The defect this crate shipped with. Where B01001 counted more people
/// than the household size table held, one open-ended "4 or more" class
/// took the whole difference as very large households (Nevada County: 1,071
/// households of 7 or more persons against 309 published). Now every size
/// class is a control and the two tables are made to agree first.
#[test]
fn people_the_size_table_cannot_hold_do_not_become_very_large_households() {
    // Households of 1 to 9 persons, and a population table 4 percent above
    // what those households hold.
    let seed = seed_sized(8);
    let pop = truth(&seed);
    let (mut bg, tr, gq) = tabulate(&seed, &pop);
    inflate_persons(&mut bg, 1.04);
    let size_names = [
        "hh_size_1",
        "hh_size_2",
        "hh_size_3",
        "hh_size_4",
        "hh_size_5",
        "hh_size_6",
        "hh_size_7_plus",
    ];

    // Default: keep the population.
    let c = controls_from(&seed, &bg, &tr, &gq, Reconcile::KeepPopulation);
    let r = &c.reconciliation[0];
    assert!(
        r.population_table_persons > r.size_table_persons * 1.03,
        "{r:?}"
    );
    assert!(r.tilt > 0.0 && !r.at_limit, "{r:?}");
    assert!(
        (r.controlled_persons - r.population_table_persons).abs()
            < 1e-6 * r.population_table_persons,
        "{r:?}"
    );
    let total = |a: &[f64; 7]| a.iter().sum::<f64>();
    assert!((total(&r.controlled) - total(&r.published)).abs() < 1e-6);
    // Shares move in order of size, and no class moves far.
    let rel: Vec<f64> = (0..7).map(|k| r.controlled[k] / r.published[k]).collect();
    assert!(rel.windows(2).all(|w| w[1] > w[0]), "{rel:?}");
    assert!(rel[0] > 0.85 && rel[6] < 1.25, "{rel:?}");
    // Every zone keeps its households, and its age controls add to the
    // people its households hold plus its group quarters residents.
    let hh = c.households;
    for (zi, t) in c.zone_targets.iter().enumerate() {
        let sizes: f64 = size_names.iter().map(|n| t[c.spec_index(n).unwrap()]).sum();
        assert!((sizes - t[hh]).abs() < 1e-6, "zone {zi}");
    }
    // The planner is warned, and the published tables go to the fit report.
    let note = c
        .notices
        .iter()
        .find(|n| n.message.starts_with("Household size and population:"))
        .expect("a notice");
    assert_eq!(note.severity, tm_data::provenance::Severity::Warning);
    assert!(
        note.message.contains("exp(t x size)") && note.message.contains("B11016"),
        "{}",
        note.message
    );
    assert!(
        c.references
            .iter()
            .any(|r| r.name == "hh_size_7_plus_published")
    );

    let s = run(&seed, &c, 6);
    for n in size_names {
        let f = s.fit.control(n).unwrap();
        assert!(
            f.region_percent.abs() < 3.0,
            "{n}: {:.2} percent",
            f.region_percent
        );
    }
    // Households of 7 or more persons stay near what the table publishes.
    let published_7: f64 = r.published[6];
    let got_7 = s
        .households
        .iter()
        .filter(|h| h.gqtype == 0 && h.persons >= 7)
        .count() as f64;
    assert!(
        got_7 <= published_7 * 1.3,
        "{got_7} against {published_7} published"
    );
    // The population is the one B01001 counts.
    let p = s.fit.control("persons_published").unwrap();
    assert!(
        p.region_percent.abs() < 1.0,
        "{:.2} percent",
        p.region_percent
    );
    let p = s.fit.control("persons_total").unwrap();
    assert!(
        p.region_percent.abs() < 1.0,
        "{:.2} percent",
        p.region_percent
    );
    // And the largest households are not copied far beyond their weight to
    // get there.
    let mean_7 = |hs: &[tm_synth::SynthHousehold]| {
        let v: Vec<f64> = hs
            .iter()
            .filter(|h| h.gqtype == 0 && h.persons >= 7)
            .map(|h| h.persons as f64)
            .collect();
        v.iter().sum::<f64>() / v.len() as f64
    };
    assert!(mean_7(&s.households) < 8.3, "{}", mean_7(&s.households));

    // The other setting: keep the size table, and say the population is short.
    let c2 = controls_from(&seed, &bg, &tr, &gq, Reconcile::KeepSizeTable);
    let r2 = &c2.reconciliation[0];
    assert_eq!(r2.tilt, 0.0);
    assert_eq!(r2.published, r2.controlled);
    let note = c2
        .notices
        .iter()
        .find(|n| n.message.starts_with("Household size and population:"))
        .unwrap();
    assert!(
        note.message.contains("kept as published"),
        "{}",
        note.message
    );
    let s2 = run(&seed, &c2, 6);
    for n in size_names {
        let f = s2.fit.control(n).unwrap();
        assert!(
            f.region_percent.abs() < 3.0,
            "{n}: {:.2} percent",
            f.region_percent
        );
    }
    let p2 = s2.fit.control("persons_published").unwrap();
    assert!(p2.region_percent < -2.5, "{:.2} percent", p2.region_percent);
}

//! `prepare` and `run` end to end with no network: a scripted server holds
//! small files in the layouts the Census Bureau and BLS publish, for one
//! county (50007) with two block groups in one tract and one PUMA.
//!
//! The server lists the 2021 to 2025 ACS summary file as published while the
//! PUMS records stop at 2020 to 2024, as happens for some weeks after every
//! ACS release. It holds no 2025 data file, so asking for one fails.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tm_data::http::{HttpRequest, HttpResponse, Transport, TransportError};
use tm_data::provenance::Severity;
use tm_data::{CountyFips, DataSession, Region, SessionOptions, YearChoice};
use tm_synth::controls::Level;
use tm_synth::{PrepareOptions, SynthOptions, prepare};

const SF: &str = "https://www2.census.gov/programs-surveys/acs/summary_file/";
const PUMS: &str = "https://www2.census.gov/programs-surveys/acs/data/pums/";
const TRACT_PUMA: &str =
    "https://www2.census.gov/geo/docs/maps-data/data/rel2020/2020_Census_Tract_to_2020_PUMA.txt";
const PL: &str = "https://www2.census.gov/programs-surveys/decennial/2020/data/01-Redistricting_File--PL_94-171/Vermont/vt2020.pl.zip";
const BLS: &str = "https://download.bls.gov/pub/time.series/cu/cu.data.1.AllItems";
const LODES_CT: &str = "https://lehd.ces.census.gov/data/lodes/LODES8/ct/";

/// A gzip file that holds `data` uncompressed (one stored block).
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).expect("a small file");
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 1];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&u32::from(len).to_le_bytes());
    out
}

/// A server that answers from a table of URLs and records what was asked.
#[derive(Clone, Default)]
struct Server {
    files: Arc<BTreeMap<String, (bool, Vec<u8>)>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Transport for Server {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.seen.lock().unwrap().push(req.url.clone());
        let (status, html, body) = match self.files.get(&req.url) {
            Some((html, body)) => (200, *html, body.clone()),
            None => (404, true, b"<html><body>Not Found</body></html>".to_vec()),
        };
        Ok(HttpResponse {
            status,
            final_url: req.url.clone(),
            headers: vec![
                ("content-length".into(), body.len().to_string()),
                (
                    "content-type".into(),
                    if html {
                        "text/html"
                    } else {
                        "application/octet-stream"
                    }
                    .into(),
                ),
            ],
            body: Box::new(Cursor::new(body)),
        })
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// A zip archive with stored (uncompressed) members.
fn zip_stored(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let (off, crc, n, nl) = (
            out.len() as u32,
            crc32(data),
            data.len() as u32,
            name.len() as u16,
        );
        for (sig, v) in [(0x0403_4b50u32, &mut out), (0x0201_4b50u32, &mut central)] {
            v.extend(sig.to_le_bytes());
            if sig == 0x0201_4b50 {
                v.extend(20u16.to_le_bytes()); // version made by
            }
            v.extend(20u16.to_le_bytes()); // version needed
            v.extend([0u8; 4]); // flags, method 0 (stored)
            v.extend([0u8, 0, 0x21, 0]); // time 0, date 1980-01-01
            v.extend(crc.to_le_bytes());
            v.extend(n.to_le_bytes());
            v.extend(n.to_le_bytes());
            v.extend(nl.to_le_bytes());
            v.extend([0u8; 2]); // extra length
        }
        out.extend(name.as_bytes());
        out.extend(*data);
        central.extend([0u8; 10]); // comment length, disk, attributes
        central.extend(off.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let (cd_off, cd_len, k) = (out.len() as u32, central.len() as u32, files.len() as u16);
    out.extend(central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(k.to_le_bytes());
    out.extend(k.to_le_bytes());
    out.extend(cd_len.to_le_bytes());
    out.extend(cd_off.to_le_bytes());
    out.extend([0u8; 2]);
    out
}

fn listing(names: &[&str]) -> Vec<u8> {
    let links: String = names
        .iter()
        .map(|n| format!("<a href=\"{n}\">{n}</a>\n"))
        .collect();
    format!("<html><body>\n{links}</body></html>").into_bytes()
}

const BG1: &str = "500070001001";
const BG2: &str = "500070001002";

/// A summary-file row: its GEO_ID and its nonzero cells as (column, value).
type Row<'a> = (&'a str, Vec<(usize, i64)>);

/// A summary-file table: its name, its number of columns, and its rows.
type Table<'a> = (&'a str, usize, Vec<Row<'a>>);

/// One table of the summary file: `rows` are `(GEO_ID, [(column, value)])`;
/// every other cell is 0, every margin 1.
fn sf_table(table: &str, columns: usize, rows: &[(&str, &[(usize, i64)])]) -> (String, Vec<u8>) {
    let mut shells = String::new();
    let mut data = String::from("GEO_ID");
    for k in 1..=columns {
        shells.push_str(&format!(
            "{table}|{k}.0|0|{table}_{k:03}|c{k}|{table} title|universe|int\n"
        ));
        data.push_str(&format!("|{table}_E{k:03}|{table}_M{k:03}"));
    }
    data.push('\n');
    for (geo, cells) in rows {
        let mut v = vec![0i64; columns];
        for &(c, x) in *cells {
            v[c - 1] = x;
        }
        data.push_str(geo);
        for x in v {
            data.push_str(&format!("|{x}|1"));
        }
        data.push('\n');
    }
    (shells, data.into_bytes())
}

/// Twenty PUMS households (sizes 1 to 5, four incomes), weight 3 each.
fn pums_csv() -> (String, String) {
    let mut h = String::from("RT,SERIALNO,PUMA,ADJINC,WGTP,NP,TYPEHUGQ,HHT,HINCP,VEH,TEN\n");
    let mut p = String::from(
        "RT,SERIALNO,PUMA,SPORDER,ADJINC,PWGTP,AGEP,SEX,ESR,SCHG,WKHP,WKWN,MIL,PINCP\n",
    );
    let mut n = 0;
    for size in 1..=5usize {
        for inc in [5_000, 55_000, 110_000, 250_000] {
            n += 1;
            let serial = format!("2024HU{n:07}");
            let hht = if size == 1 { 6 } else { 1 };
            h.push_str(&format!(
                "H,{serial},00100,1015250,3,{size},1,{hht},{inc},1,1\n"
            ));
            // An adult at work, a senior, then children of 8, 3, and 12.
            let people = [
                (30, "1", "", "40", "50", "4"),
                (67, "6", "", "", "", "4"),
                (8, "", "04", "", "", ""),
                (3, "", "", "", "", ""),
                (12, "", "08", "", "", ""),
            ];
            for (s, (age, esr, schg, wkhp, wkwn, mil)) in people.iter().take(size).enumerate() {
                p.push_str(&format!(
                    "P,{serial},00100,{},1015250,3,{age},1,{esr},{schg},{wkhp},{wkwn},{mil},1000\n",
                    s + 1
                ));
            }
        }
    }
    (h, p)
}

/// The server: ACS 2024 and 2025 listed, data for 2024 only; PUMS 2024 only.
fn server(pums_years: &[u16]) -> Server {
    let mut f: BTreeMap<String, (bool, Vec<u8>)> = BTreeMap::new();
    let county = "0500000US50007";
    let (g1, g2) = (format!("1500000US{BG1}"), format!("1500000US{BG2}"));
    let tract = "1400000US50007000100";
    // Households 40 and 20. Sizes: 10, 14, 8, 6, 2 and 5, 7, 4, 3, 1.
    // Persons in households 96 and 48, plus 2 nursing facility residents.
    let tables: Vec<Table<'_>> = vec![
        (
            "B11001",
            9,
            vec![
                (
                    county,
                    vec![(1, 60), (2, 39), (3, 30), (4, 9), (7, 21), (8, 15), (9, 6)],
                ),
                (
                    &g1,
                    vec![(1, 40), (2, 26), (3, 20), (4, 6), (7, 14), (8, 10), (9, 4)],
                ),
                (
                    &g2,
                    vec![(1, 20), (2, 13), (3, 10), (4, 3), (7, 7), (8, 5), (9, 2)],
                ),
            ],
        ),
        (
            "B11016",
            16,
            vec![
                (
                    county,
                    vec![(1, 60), (3, 17), (4, 12), (5, 9), (6, 3), (10, 15), (11, 4)],
                ),
                (
                    &g1,
                    vec![(1, 40), (3, 10), (4, 8), (5, 6), (6, 2), (10, 10), (11, 4)],
                ),
                (&g2, vec![(1, 20), (3, 7), (4, 4), (5, 3), (6, 1), (10, 5)]),
            ],
        ),
        (
            "B19001",
            17,
            vec![
                (county, vec![(1, 60), (2, 15), (11, 15), (14, 15), (17, 15)]),
                (&g1, vec![(1, 40), (2, 10), (11, 10), (14, 10), (17, 10)]),
                (&g2, vec![(1, 20), (2, 5), (11, 5), (14, 5), (17, 5)]),
            ],
        ),
        (
            "B01001",
            49,
            vec![
                (
                    county,
                    vec![(1, 146), (3, 6), (4, 15), (11, 45), (15, 45), (20, 35)],
                ),
                (
                    &g1,
                    vec![(1, 98), (3, 4), (4, 10), (11, 30), (15, 30), (20, 24)],
                ),
                (
                    &g2,
                    vec![(1, 48), (3, 2), (4, 5), (11, 15), (15, 15), (20, 11)],
                ),
            ],
        ),
        (
            "B08202",
            22,
            vec![
                (county, vec![(1, 60), (2, 15), (3, 25), (4, 15), (5, 5)]),
                (tract, vec![(1, 60), (2, 15), (3, 25), (4, 15), (5, 5)]),
            ],
        ),
        (
            "B26001",
            1,
            vec![(county, vec![(1, 2)]), (tract, vec![(1, 2)])],
        ),
    ];
    let mut shells = String::from("Table ID|Line|Indent|Unique ID|Label|Title|Universe|Type\n");
    let mut names_2024 = Vec::new();
    let mut names_2025 = Vec::new();
    for (t, n, rows) in &tables {
        let rows: Vec<(&str, &[(usize, i64)])> =
            rows.iter().map(|(g, c)| (*g, c.as_slice())).collect();
        let (s, data) = sf_table(t, *n, &rows);
        shells.push_str(&s);
        let lower = t.to_ascii_lowercase();
        f.insert(
            format!("{SF}2024/table-based-SF/data/5YRData/acsdt5y2024-{lower}.dat"),
            (false, data),
        );
        names_2024.push(format!("acsdt5y2024-{lower}.dat"));
        names_2025.push(format!("acsdt5y2025-{lower}.dat"));
    }
    f.insert(SF.into(), (true, listing(&["2023/", "2024/", "2025/"])));
    for (y, names) in [(2024, &names_2024), (2025, &names_2025)] {
        f.insert(
            format!("{SF}{y}/table-based-SF/data/"),
            (true, listing(&["5YRData/"])),
        );
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        f.insert(
            format!("{SF}{y}/table-based-SF/data/5YRData/"),
            (true, listing(&refs)),
        );
    }
    f.insert(
        format!("{SF}2024/table-based-SF/documentation/ACS20245YR_Table_Shells.txt"),
        (false, shells.into_bytes()),
    );
    // PUMS.
    let years: Vec<String> = pums_years.iter().map(|y| format!("{y}/")).collect();
    let refs: Vec<&str> = years.iter().map(String::as_str).collect();
    f.insert(PUMS.into(), (true, listing(&refs)));
    let (h, p) = pums_csv();
    for y in pums_years {
        f.insert(
            format!("{PUMS}{y}/5-Year/"),
            (true, listing(&["csv_hvt.zip", "csv_pvt.zip"])),
        );
    }
    f.insert(
        format!("{PUMS}2024/5-Year/csv_hvt.zip"),
        (false, zip_stored(&[("psam_h50.csv", h.as_bytes())])),
    );
    f.insert(
        format!("{PUMS}2024/5-Year/csv_pvt.zip"),
        (false, zip_stored(&[("psam_p50.csv", p.as_bytes())])),
    );
    // Tract to PUMA, with Connecticut under its former counties as published.
    f.insert(
        TRACT_PUMA.into(),
        (
            false,
            b"STATEFP,COUNTYFP,TRACTCE,PUMA5CE\n09,001,010101,20100\n50,007,000100,00100\n"
                .to_vec(),
        ),
    );
    // The LODES block crosswalk for Connecticut: one 2020 block of former
    // county 09001, now in planning region 09110.
    let xwalk = b"tabblk2020,st,cty\n090010101011000,09,09110\n";
    f.insert(
        format!("{LODES_CT}version.txt"),
        (
            false,
            b"CT (Connecticut)\nData Vintage: 20261014_0725\nRelease Format Version 8.5\n".to_vec(),
        ),
    );
    f.insert(
        format!("{LODES_CT}ct_xwalk.csv.gz"),
        (false, gzip_stored(xwalk)),
    );
    f.insert(
        format!("{LODES_CT}ct_xwalk.csv.sha256sum"),
        (
            false,
            format!("{}  ct_xwalk.csv\n", tm_data::sha256::sha256_hex(xwalk)).into_bytes(),
        ),
    );
    // 2020 Census redistricting file: two block groups, 2 nursing residents.
    let geo_line = |logrec: &str, geoid: &str, pop: &str| {
        let mut v = vec![""; 97];
        (v[0], v[1], v[2], v[7], v[8], v[90]) = ("PLST", "VT", "150", logrec, geoid, pop);
        v.join("|")
    };
    let geo = format!(
        "{}\n{}\n",
        geo_line("0000001", &format!("1500000US{BG1}"), "98"),
        geo_line("0000002", &format!("1500000US{BG2}"), "48")
    );
    let seg =
        "PLST|VT|000|03|0000001|2|2|0|0|2|0|0|0|0|0\nPLST|VT|000|03|0000002|0|0|0|0|0|0|0|0|0|0\n";
    f.insert(
        PL.into(),
        (
            false,
            zip_stored(&[
                ("vtgeo2020.pl", geo.as_bytes()),
                ("vt000032020.pl", seg.as_bytes()),
            ]),
        ),
    );
    f.insert(
        BLS.into(),
        (
            false,
            b"series_id\tyear\tperiod\tvalue\tfootnote_codes\n\
              CUUR0000SA0\t2000\tM13\t172.2\t\n\
              CUUR0000SA0\t2024\tM13\t313.689\t\n"
                .to_vec(),
        ),
    );
    Server {
        files: Arc::new(f),
        seen: Arc::default(),
    }
}

fn session(server: &Server, tag: &str) -> (DataSession, PathBuf) {
    let dir = std::env::temp_dir().join(format!("tm-synth-offline-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut o = SessionOptions::new(&dir);
    o.retry.max_attempts = 1;
    o.retry.base_delay = Duration::ZERO;
    (
        DataSession::with_transport(o, Box::new(server.clone())).unwrap(),
        dir,
    )
}

fn region(state: &str, county: &str) -> Region {
    Region::new("test", [CountyFips::new(state, county).unwrap()]).unwrap()
}

fn options() -> PrepareOptions {
    PrepareOptions {
        range_requests: false,
        ..PrepareOptions::default()
    }
}

fn zones() -> Vec<String> {
    vec![BG1.to_string(), BG2.to_string()]
}

#[test]
fn prepare_uses_the_newest_release_both_sources_have() {
    let srv = server(&[2023, 2024]);
    let (mut s, dir) = session(&srv, "release");
    let p = prepare(&mut s, &region("50", "007"), &zones(), &options()).unwrap();
    // The ACS summary file is listed through 2025, the PUMS through 2024.
    assert_eq!(p.acs_year, 2024);
    let note = p
        .notices
        .iter()
        .find(|n| n.message.contains("2021 to 2025"))
        .expect("a notice about the release");
    assert_eq!(note.severity, Severity::Warning);
    assert!(
        note.message
            .contains("ACS 5-year summary file covers 2021 to 2025")
            && note.message.contains("uses 2020 to 2024 for both"),
        "{}",
        note.message
    );
    // Nothing of the 2025 release was asked for beyond its listings.
    let seen = srv.seen.lock().unwrap().clone();
    assert!(
        !seen
            .iter()
            .any(|u| u.contains("acsdt5y2025") || u.contains("/2025/5-Year/csv")),
        "{seen:?}"
    );
    // The tract to PUMA file is read before anything large.
    assert_eq!(seen[0], TRACT_PUMA);

    // Dollars: one 2024 dollar is 172.2 / 313.689 year-2000 dollars.
    assert!((p.income_factor_to_2000 - 172.2 / 313.689).abs() < 1e-12);
    assert!(p.income_factor_to_2000 < 1.0);
    assert_eq!(p.income_breaks.len(), 3);
    assert_eq!(p.income_breaks[0].snapped_acs, 50_000.0);
    // Seed and controls.
    assert_eq!(p.seed.units.len(), 20);
    let c = &p.controls;
    assert_eq!(c.zones.len(), 2);
    assert_eq!(c.zones[0].puma, "00100");
    assert_eq!(c.zone_targets[0][c.households], 40.0);
    assert_eq!(c.zone_targets[1][c.households], 20.0);
    for (n, want) in [
        ("hh_size_1", 10.0),
        ("hh_size_2", 14.0),
        ("hh_size_5", 2.0),
        ("hh_size_7_plus", 0.0),
    ] {
        let got = c.zone_targets[0][c.spec_index(n).unwrap()];
        assert!((got - want).abs() < 1e-6, "{n}: {got}");
    }
    let w = c.spec_index("hh_workers_1").unwrap();
    assert_eq!(c.specs[w].level, Level::Tract);
    assert_eq!(c.tract_targets["50007000100"][w], 25.0);
    // The two nursing facility residents come out of ages 65 and over: the
    // tables hold 96 and 48 people in households, which the age controls
    // add to.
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
    assert!((ages - 96.0).abs() < 1e-6, "{ages}");
    assert!((c.zone_targets[0][c.spec_index("age_65_plus").unwrap()] - 22.0).abs() < 1e-6);
    assert_eq!(p.institutional_gq_omitted_2020, 2);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn run_writes_year_2000_dollars_and_disjoint_ids() {
    let srv = server(&[2024]);
    let (mut s, dir) = session(&srv, "run");
    let (p, syn) = tm_synth::run(
        &mut s,
        &region("50", "007"),
        &zones(),
        &options(),
        &SynthOptions {
            seed: 1,
            ..SynthOptions::default()
        },
    )
    .unwrap();
    assert_eq!(p.acs_year, 2024);
    assert!(
        syn.notices
            .iter()
            .any(|n| n.message.contains("uses 2020 to 2024 for both"))
    );
    assert_eq!(syn.households.len(), 60);
    // HINCP 55,000 is 55,838.75 in 2024 dollars and 30,653 in 2000 dollars.
    let want = (55_000.0_f64 * 1.01525 * 172.2 / 313.689).round() as i64;
    assert_eq!(want, 30_653);
    let h = syn
        .households
        .iter()
        .find(|h| h.income_acs == 55_839)
        .expect("a household with HINCP 55,000");
    assert_eq!(h.income_2000, want);
    assert!(syn.households.iter().all(|h| h.income_2000 <= h.income_acs));
    assert_eq!(syn.persons[0].perid, 61);
    // Every notice of the preparation reaches the result.
    assert!(syn.notices.len() >= p.notices.len());
    assert!(
        syn.notices
            .iter()
            .any(|n| n.message.starts_with("Household size and population:"))
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn releases_and_regions_that_cannot_be_placed_stop_early_with_the_reason() {
    // A release coded with 2010 PUMAs is refused before any ACS download.
    let srv = server(&[2024]);
    let (mut s, dir) = session(&srv, "old");
    let o = PrepareOptions {
        year: YearChoice::Year(2021),
        ..options()
    };
    let e = prepare(&mut s, &region("50", "007"), &zones(), &o)
        .unwrap_err()
        .to_string();
    assert!(e.contains("2010 PUMAs"), "{e}");
    assert_eq!(srv.seen.lock().unwrap().as_slice(), [TRACT_PUMA]);
    std::fs::remove_dir_all(&dir).ok();

    // A Connecticut planning region: the 2020 file lists the former
    // counties, and the zone's tract is found through the LODES block
    // crosswalk. The PUMA step passes, and the run stops at the next one
    // only because this server has no Connecticut PUMS files.
    let srv = server(&[2024]);
    let (mut s, dir) = session(&srv, "ct");
    let e = prepare(
        &mut s,
        &region("09", "110"),
        &["091100101011".to_string()],
        &options(),
    )
    .unwrap_err()
    .to_string();
    assert!(!e.contains("tract to PUMA"), "{e}");
    assert!(e.contains("PUMS"), "{e}");
    let seen = srv.seen.lock().unwrap().clone();
    assert_eq!(
        &seen[..4],
        [
            TRACT_PUMA.to_string(),
            format!("{LODES_CT}version.txt"),
            format!("{LODES_CT}ct_xwalk.csv.gz"),
            format!("{LODES_CT}ct_xwalk.csv.sha256sum"),
        ]
    );
    assert!(
        s.ledger()
            .notices
            .iter()
            .any(|n| n.message.contains("two sets of county codes")),
        "{:?}",
        s.ledger().notices
    );
    std::fs::remove_dir_all(&dir).ok();

    // A zone whose tract the crosswalk does not place in the region is
    // still refused, by name.
    let srv = server(&[2024]);
    let (mut s, dir) = session(&srv, "ct-zone");
    let e = prepare(
        &mut s,
        &region("09", "110"),
        &["091100999991".to_string()],
        &options(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("block group 091100999991 is not in a tract of the region"),
        "{e}"
    );
    std::fs::remove_dir_all(&dir).ok();

    // A tract is not a zone.
    let srv = server(&[2024]);
    let (mut s, dir) = session(&srv, "tract");
    let e = prepare(
        &mut s,
        &region("50", "007"),
        &["50007000100".to_string()],
        &options(),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("tract zones are not supported"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

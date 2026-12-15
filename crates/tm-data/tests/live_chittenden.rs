//! Live tests against the Census Bureau servers for one small region:
//! Chittenden County, Vermont (state 50, county 007).
//!
//! Run with `cargo test -p tm-data -- --ignored --nocapture`. They download
//! about 600 MB the first time (the six national ACS table files are most of
//! it) into `<repo>/.cache/tm-data/`, which git ignores. The Census API checks
//! need `CENSUS_API_KEY` in the environment or in `<repo>/.env`.
//!
//! The checks compare results with independent figures, not just that parsing
//! succeeds.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use tm_data::acs::{
    AcsData, AcsGeography, AcsLevel, AcsOptions, AcsSource, AcsValue, MODEL_TABLES,
};
use tm_data::lodes::{LodesOptions, LodesRegion, OdPart};
use tm_data::provenance::CacheStatus;
use tm_data::tiger::{Boundaries, TigerLayer};
use tm_data::{
    ApiKey, CountyFips, DataError, DataSession, NetworkMode, Region, SessionOptions, YearChoice,
};

/// The county's household count in the 2020 to 2024 ACS, confirmed by the
/// owner on 2026-11-14 from the Census Data API.
const CHITTENDEN_HOUSEHOLDS_2024: i64 = 71_456;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn cache_root(sub: &str) -> PathBuf {
    repo_root().join(".cache").join("tm-data").join(sub)
}

fn region() -> Region {
    Region::new(
        "Chittenden County, Vermont",
        [CountyFips::new("50", "007").unwrap()],
    )
    .unwrap()
}

fn key() -> ApiKey {
    ApiKey::from_env_or_dotenv(&repo_root().join(".env"))
        .expect("the key is readable")
        .expect("these live checks need CENSUS_API_KEY in the environment or in <repo>/.env")
}

fn session(sub: &str, mode: NetworkMode, key: Option<ApiKey>) -> DataSession {
    let mut opts = SessionOptions::new(cache_root(sub));
    opts.mode = mode;
    let mut s = DataSession::new(opts).unwrap();
    s.set_api_key(key);
    s
}

/// Everything one pass over the region produces.
struct Pass {
    counties_total: usize,
    chittenden_gaz_aland: i64,
    county: Boundaries,
    tracts: Boundaries,
    bgs: Boundaries,
    acs_sf: AcsData,
    acs_api: AcsData,
    vt_households_api: i64,
    vt_population_api: i64,
    lodes: LodesRegion,
    pums: Vec<PumsSummary>,
}

#[derive(Debug, PartialEq)]
struct PumsSummary {
    state: String,
    households: usize,
    persons: usize,
    wgtp_all: i64,
    wgtp_occupied: i64,
    wgtp_vacant: i64,
    wgtp_gq: i64,
    pwgtp: i64,
    h_columns: usize,
    p_columns: usize,
    puma_count: usize,
}

fn run_pass(s: &mut DataSession) -> Pass {
    let r = region();
    let list = s.county_list(YearChoice::Latest).unwrap();
    let ch = list
        .find("50007")
        .expect("Chittenden is in the county list")
        .clone();
    assert_eq!(ch.name, "Chittenden County");

    let county = s
        .tiger_boundaries(TigerLayer::County, &r, YearChoice::Latest)
        .unwrap();
    let tracts = s
        .tiger_boundaries(TigerLayer::Tract, &r, YearChoice::Latest)
        .unwrap();
    let bgs = s
        .tiger_boundaries(TigerLayer::BlockGroup, &r, YearChoice::Latest)
        .unwrap();

    let sf_opts = AcsOptions {
        range_requests: false,
        ..AcsOptions::default()
    };
    let acs_sf = s.acs_tables(&r, &MODEL_TABLES, sf_opts).unwrap();
    let api_opts = AcsOptions {
        source: AcsSource::CensusApi,
        ..AcsOptions::default()
    };
    let acs_api = s.acs_tables(&r, &MODEL_TABLES, api_opts).unwrap();
    let y = acs_sf.vintage.last_year;
    let vt = tm_data::StateFips::new("50").unwrap();
    let st_hh = s
        .acs_api_table("B11001", y, &AcsGeography::State(vt.clone()))
        .unwrap();
    let vt_households_api = st_hh
        .estimate("0400000US50", "B11001_001")
        .and_then(AcsValue::as_int)
        .unwrap();
    let st_pop = s
        .acs_api_table("B01001", y, &AcsGeography::State(vt))
        .unwrap();
    let vt_population_api = st_pop
        .estimate("0400000US50", "B01001_001")
        .and_then(AcsValue::as_int)
        .unwrap();

    let lodes = s.lodes(&r, LodesOptions::default()).unwrap();

    let pums = s
        .pums(&r, YearChoice::Latest)
        .unwrap()
        .into_iter()
        .map(|p| {
            let h = &p.households;
            let occupied =
                |row: usize| h.get(row, "TYPEHUGQ") == Some("1") && h.get(row, "NP") != Some("0");
            let vacant =
                |row: usize| h.get(row, "TYPEHUGQ") == Some("1") && h.get(row, "NP") == Some("0");
            let pumas: BTreeSet<&str> = (0..h.len()).map(|row| h.puma(row)).collect();
            PumsSummary {
                state: h.state.code().to_string(),
                households: h.len(),
                persons: p.persons.len(),
                wgtp_all: h.weight_sum(),
                wgtp_occupied: h.weight_sum_where(occupied),
                wgtp_vacant: h.weight_sum_where(vacant),
                wgtp_gq: h.weight_sum_where(|row| h.get(row, "TYPEHUGQ") != Some("1")),
                pwgtp: p.persons.weight_sum(),
                h_columns: h.columns.len(),
                p_columns: p.persons.columns.len(),
                puma_count: pumas.len(),
            }
        })
        .collect();

    Pass {
        counties_total: list.counties.len(),
        chittenden_gaz_aland: ch.land_area_m2,
        county,
        tracts,
        bgs,
        acs_sf,
        acs_api,
        vt_households_api,
        vt_population_api,
        lodes,
        pums,
    }
}

/// Compares two ACS results cell by cell. Returns the number of cells compared.
fn assert_same_acs(a: &AcsData, b: &AcsData, what: &str) -> usize {
    assert_eq!(a.vintage, b.vintage, "{what}: vintage");
    let mut cells = 0;
    for t in &a.tables {
        let u = b
            .table(&t.table_id)
            .unwrap_or_else(|| panic!("{what}: {} missing", t.table_id));
        assert_eq!(t.columns, u.columns, "{what}: {} columns", t.table_id);
        let ga: Vec<&str> = t.rows.iter().map(|r| r.geo_id.as_str()).collect();
        let gb: Vec<&str> = u.rows.iter().map(|r| r.geo_id.as_str()).collect();
        assert_eq!(ga, gb, "{what}: {} geographies", t.table_id);
        for (ra, rb) in t.rows.iter().zip(&u.rows) {
            for (c, col) in t.columns.iter().enumerate() {
                assert_eq!(
                    ra.estimates[c], rb.estimates[c],
                    "{what}: {} {} estimate {}",
                    t.table_id, ra.geo_id, col.id
                );
                assert_eq!(
                    ra.moes[c], rb.moes[c],
                    "{what}: {} {} margin {}",
                    t.table_id, ra.geo_id, col.id
                );
                cells += 2;
            }
        }
    }
    cells
}

fn gz_lines(path: &Path) -> impl Iterator<Item = String> {
    let f = std::fs::File::open(path).unwrap();
    BufReader::new(flate2::read::GzDecoder::new(f))
        .lines()
        .map(|l| l.unwrap())
}

/// Sums column `col` over rows whose first field starts with `prefix`, read
/// straight from the cached .gz file with no help from the crate's parser.
fn direct_sum(path: &Path, col: &str, prefix: &str, field: usize) -> i64 {
    let mut lines = gz_lines(path);
    let header = lines.next().unwrap();
    let i = header.split(',').position(|h| h == col).unwrap();
    lines
        .filter(|l| l.split(',').nth(field).unwrap().starts_with(prefix))
        .map(|l| l.split(',').nth(i).unwrap().parse::<i64>().unwrap())
        .sum()
}

fn cached_path(s: &DataSession, id_prefix: &str) -> PathBuf {
    let r = s
        .ledger()
        .records_for(id_prefix)
        .next()
        .unwrap_or_else(|| panic!("no ledger record for {id_prefix}"));
    s.cache().root().join(&r.cache_path)
}

/// True when the file, its name, or any name under the cache contains `needle`.
fn tree_contains(root: &Path, needle: &[u8]) -> Vec<String> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            if name.as_bytes().windows(needle.len()).any(|w| w == needle) {
                hits.push(format!("name: {}", p.display()));
            }
            if p.is_dir() {
                stack.push(p);
            } else {
                let mut f = std::fs::File::open(&p).unwrap();
                let mut buf = vec![0u8; 1 << 20];
                let mut tail: Vec<u8> = Vec::new();
                loop {
                    let n = f.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    let mut window = std::mem::take(&mut tail);
                    window.extend_from_slice(&buf[..n]);
                    if window.windows(needle.len()).any(|w| w == needle) {
                        hits.push(format!("content: {}", p.display()));
                        break;
                    }
                    let keep = needle.len().saturating_sub(1).min(window.len());
                    tail = window[window.len() - keep..].to_vec();
                }
            }
        }
    }
    hits
}

#[test]
#[ignore = "live: downloads about 600 MB from census.gov on the first run"]
fn chittenden_county_live() {
    let key = key();
    let r = region();

    // ---------------------------------------------------------------- pass 1
    let t0 = Instant::now();
    let mut s1 = session("main", NetworkMode::Online, Some(key.clone()));
    let progress_calls = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let pc = progress_calls.clone();
    s1.set_progress(Some(Box::new(move |_p| {
        pc.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    })));
    let p1 = run_pass(&mut s1);
    let stats1 = s1.stats();
    let secs1 = t0.elapsed().as_secs_f64();
    println!("== pass 1 (online, main cache)");
    println!(
        "   requests {}, bytes received {} ({:.1} MB), files downloaded {}, {:.1} s, progress callbacks {}",
        stats1.requests,
        stats1.bytes_received,
        stats1.bytes_received as f64 / 1e6,
        stats1.files_downloaded,
        secs1,
        progress_calls.load(std::sync::atomic::Ordering::Relaxed)
    );

    // Vintages.
    println!(
        "   vintages: Gazetteer {} | TIGER county {} tract {} bg {} | ACS {} | LODES {} (release {}, data vintage {}) | PUMS {}",
        s1.ledger()
            .records_for("census-gazetteer")
            .next()
            .unwrap()
            .vintage,
        p1.county.year,
        p1.tracts.year,
        p1.bgs.year,
        p1.acs_sf.vintage,
        p1.lodes.states[0].year,
        p1.lodes.states[0].release_format,
        p1.lodes.states[0].data_vintage,
        s1.ledger().records_for("acs5-pums").next().unwrap().vintage
    );

    // County list and TIGER county: land area agrees between two products.
    println!("   county list: {} counties", p1.counties_total);
    assert!(p1.counties_total > 3000);
    assert_eq!(p1.county.features.len(), 1);
    let cf = &p1.county.features[0];
    assert_eq!(cf.geoid, "50007");
    println!(
        "   CHECK county land area: TIGER {} m2 vs Gazetteer {} m2 (same year {})",
        cf.land_area_m2, p1.chittenden_gaz_aland, p1.county.year
    );
    assert_eq!(cf.land_area_m2, p1.chittenden_gaz_aland);

    // TIGER block groups vs TIGERweb and vs the ACS geography list.
    let bg_geoids: BTreeSet<String> = p1.bgs.features.iter().map(|f| f.geoid.clone()).collect();
    assert!(
        p1.bgs.features.iter().all(|f| f.geoid.starts_with("50007")),
        "a block group outside 50007"
    );
    assert!(
        p1.bgs
            .features
            .iter()
            .all(|f| f.rings.iter().any(|r| r.exterior) && f.internal_point.lon < -72.0)
    );
    let tw_url = format!(
        "https://tigerweb.geo.census.gov/arcgis/rest/services/TIGERweb/tigerWMS_ACS{}/MapServer/10/query?where=STATE%3D%2750%27%20AND%20COUNTY%3D%27007%27&returnCountOnly=true&f=json",
        p1.bgs.year
    );
    let (body, _) = s1
        .fetcher_mut()
        .get_bytes(
            &tw_url,
            false,
            tm_data::fetch::Expect::Json,
            "TIGERweb count",
            10_000,
        )
        .unwrap();
    let tw: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let tw_count = tw["count"].as_u64().unwrap() as usize;
    let api_bg: BTreeSet<String> = p1
        .acs_api
        .table("B11001")
        .unwrap()
        .rows_at(AcsLevel::BlockGroup)
        .map(|r| r.geoid().to_string())
        .collect();
    println!(
        "   CHECK TIGER {} block groups: {} in the shapefile, {} from TIGERweb tigerWMS_ACS{}, {} in the ACS {} API geography list; tracts {}",
        p1.bgs.year,
        bg_geoids.len(),
        tw_count,
        p1.bgs.year,
        api_bg.len(),
        p1.acs_sf.vintage,
        p1.tracts.features.len()
    );
    assert_eq!(bg_geoids.len(), tw_count);
    if bg_geoids != api_bg {
        println!(
            "   NOTE TIGER {} and ACS {} block-group GEOIDs differ: {:?}",
            p1.bgs.year,
            p1.acs_sf.vintage,
            bg_geoids.symmetric_difference(&api_bg).collect::<Vec<_>>()
        );
    }
    assert_eq!(bg_geoids.len(), api_bg.len());

    // ACS: summary file and API agree cell by cell, for all six tables.
    let cells = assert_same_acs(&p1.acs_sf, &p1.acs_api, "summary file vs API");
    for t in &p1.acs_sf.tables {
        let n_bg = t.rows_at(AcsLevel::BlockGroup).count();
        let n_missing = t
            .rows
            .iter()
            .flat_map(|r| r.estimates.iter().chain(&r.moes))
            .filter(|v| !matches!(v, AcsValue::Int(x) if *x >= 0))
            .count();
        println!(
            "   ACS {} ({}): {} block groups + {} county row, {} columns, {} cells not a plain count; {}",
            t.table_id,
            t.title,
            n_bg,
            t.rows_at(AcsLevel::County).count(),
            t.columns.len(),
            n_missing,
            t.obtained_by
        );
    }
    println!(
        "   CHECK summary file vs API: {cells} estimate and margin cells identical across 6 tables"
    );
    let hh = p1.acs_sf.table("B11001").unwrap();
    let bg_sum: i64 = hh
        .rows_at(AcsLevel::BlockGroup)
        .map(|r| r.estimates[0].as_int().unwrap())
        .sum();
    let api_county = p1
        .acs_api
        .table("B11001")
        .unwrap()
        .estimate("0500000US50007", "B11001_001")
        .and_then(AcsValue::as_int)
        .unwrap();
    println!(
        "   CHECK households: block groups sum {bg_sum}; API county figure {api_county}; owner's figure {CHITTENDEN_HOUSEHOLDS_2024}"
    );
    assert_eq!(bg_sum, api_county);
    assert_eq!(api_county, CHITTENDEN_HOUSEHOLDS_2024);

    // The national files are sorted by GEO_ID (byte order), which the range
    // path relies on. Checked over every line of all six files.
    for t in MODEL_TABLES {
        let p = cached_path(&s1, &format!("acs5-sf-{}", t.to_ascii_lowercase()));
        let f = BufReader::new(std::fs::File::open(&p).unwrap());
        let mut prev: Option<String> = None;
        let mut n = 0u64;
        for line in f.lines().skip(1) {
            let line = line.unwrap();
            let key = line.split('|').next().unwrap().to_string();
            if let Some(pk) = &prev {
                assert!(key.as_bytes() > pk.as_bytes(), "{t}: {key} after {pk}");
            }
            prev = Some(key);
            n += 1;
        }
        println!("   CHECK {t} national file: {n} rows, strictly increasing GEO_ID");
    }

    // LODES.
    let lv = &p1.lodes.states[0];
    let wac_path = cached_path(&s1, "lodes8-wac-vt");
    let direct_c000 = direct_sum(&wac_path, "C000", "50007", 0);
    let bg_c000 = lv.wac_block_groups.total("C000").unwrap();
    println!(
        "   CHECK LODES {} WAC jobs in county: block groups sum {bg_c000}; direct sum of block rows {direct_c000} ({} blocks, {} block groups)",
        lv.year,
        lv.wac_blocks.rows.len(),
        lv.wac_block_groups.rows.len()
    );
    assert_eq!(bg_c000, direct_c000);
    let in_county = |g: &str| g.starts_with("50007");
    let od_main_w = lv
        .od
        .total_where("S000", |f| {
            f.part == OdPart::Main && in_county(&f.w_geocode)
        })
        .unwrap();
    let od_aux_w = lv
        .od
        .total_where("S000", |f| f.part == OdPart::Aux && in_county(&f.w_geocode))
        .unwrap();
    println!(
        "   CHECK LODES OD with workplace in county: main {od_main_w} + aux {od_aux_w} = {} vs WAC {bg_c000}",
        od_main_w + od_aux_w
    );
    assert_eq!(od_main_w + od_aux_w, bg_c000);
    let rac_c000 = lv.rac_block_groups.total("C000").unwrap();
    let od_main_h = lv
        .od
        .total_where("S000", |f| {
            f.part == OdPart::Main && in_county(&f.h_geocode)
        })
        .unwrap();
    let rac_direct = direct_sum(&cached_path(&s1, "lodes8-rac-vt"), "C000", "50007", 0);
    println!(
        "   LODES RAC jobs held by county residents: {rac_c000} (direct {rac_direct}); OD main flows with home in county {od_main_h}"
    );
    assert_eq!(rac_c000, rac_direct);
    println!(
        "   LODES crosswalk rows in county: {}",
        lv.crosswalk.rows.len()
    );

    // PUMS.
    for ps in &p1.pums {
        println!(
            "   PUMS {} ({}): {} housing-unit and group-quarters records, {} person records, {} PUMAs, {} and {} columns",
            ps.state,
            p1.acs_sf.vintage,
            ps.households,
            ps.persons,
            ps.puma_count,
            ps.h_columns,
            ps.p_columns
        );
        println!(
            "   CHECK PUMS household weights: all records {} = occupied {} + vacant {} + group-quarters records {}",
            ps.wgtp_all, ps.wgtp_occupied, ps.wgtp_vacant, ps.wgtp_gq
        );
        let diff = ps.wgtp_occupied - p1.vt_households_api;
        println!(
            "   CHECK PUMS occupied-unit weight sum {} vs ACS statewide households {} (API): difference {diff} ({:+.3} percent)",
            ps.wgtp_occupied,
            p1.vt_households_api,
            100.0 * diff as f64 / p1.vt_households_api as f64
        );
        let pdiff = ps.pwgtp - p1.vt_population_api;
        println!(
            "   PUMS person weight sum {} vs ACS statewide population {} (API): difference {pdiff}",
            ps.pwgtp, p1.vt_population_api
        );
        assert_eq!(ps.wgtp_all, ps.wgtp_occupied + ps.wgtp_vacant + ps.wgtp_gq);
    }

    // Provenance: every dataset used is in the ledger, and every checksum
    // matches a re-hash of the cached file.
    let ledger = s1.take_ledger();
    let ids: BTreeSet<&str> = ledger
        .records
        .iter()
        .map(|r| r.dataset_id.as_str())
        .collect();
    let mut expected_ids = vec![
        "census-gazetteer-counties".to_string(),
        "tiger-county-us".into(),
        "tiger-tract-50".into(),
        "tiger-bg-50".into(),
        "acs5-table-shells".into(),
        "lodes8-wac-vt-S000-JT00".into(),
        "lodes8-rac-vt-S000-JT00".into(),
        "lodes8-od-main-vt-JT00".into(),
        "lodes8-od-aux-vt-JT00".into(),
        "lodes8-xwalk-vt".into(),
        "acs5-pums-h-vt".into(),
        "acs5-pums-p-vt".into(),
    ];
    for t in MODEL_TABLES {
        expected_ids.push(format!("acs5-sf-{}", t.to_ascii_lowercase()));
        expected_ids.push(format!("acs5-api-{}", t.to_ascii_lowercase()));
    }
    for id in &expected_ids {
        assert!(ids.contains(id.as_str()), "ledger lacks {id}");
    }
    let verify = ledger.verify(s1.cache());
    let bad: Vec<_> = verify.iter().filter(|v| !v.ok).collect();
    println!(
        "   CHECK provenance: {} records, {} dataset IDs, {} notices; re-hash matches for {} of {}",
        ledger.records.len(),
        ids.len(),
        ledger.notices.len(),
        verify.len() - bad.len(),
        verify.len()
    );
    assert!(bad.is_empty(), "{bad:?}");
    for rec in &ledger.records {
        assert!(
            !rec.license.is_empty()
                && !rec.attribution.is_empty()
                && !rec.vintage_method.is_empty()
        );
        assert_eq!(rec.sha256.len(), 64);
    }
    let lodes_rec = ledger.records_for("lodes8-wac").next().unwrap();
    assert!(
        lodes_rec
            .publisher_checksum
            .as_ref()
            .is_some_and(|c| c.verified)
    );
    for n in &ledger.notices {
        println!(
            "   notice [{:?}] {}: {}",
            n.severity, n.dataset_id, n.message
        );
    }
    let ledger_json = ledger.to_json();
    std::fs::write(cache_root("main").join("ledger-pass1.json"), &ledger_json).unwrap();

    // The key appears nowhere: not in the ledger, not in any cached file or
    // file name, not in an error message.
    let k = std::env::var("CENSUS_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let raw = k.unwrap_or_else(|| {
        let text = std::fs::read_to_string(repo_root().join(".env")).unwrap();
        text.lines()
            .find_map(|l| l.trim().strip_prefix("CENSUS_API_KEY="))
            .unwrap()
            .trim()
            .trim_matches('"')
            .to_string()
    });
    assert!(!ledger_json.contains(&raw), "the key is in the ledger");
    let hits = tree_contains(&repo_root().join(".cache").join("tm-data"), raw.as_bytes());
    assert!(hits.is_empty(), "the key was found in the cache: {hits:?}");
    let api_recs = ledger.records_for("acs5-api").count();
    assert!(
        ledger
            .records_for("acs5-api")
            .all(|r| r.source_url.ends_with("&key=REDACTED") || !r.source_url.contains("key="))
    );
    println!(
        "   CHECK key: absent from the ledger ({api_recs} API records show key=REDACTED) and from every file and name under .cache/tm-data"
    );

    // ---------------------------------------------------------------- pass 2
    let mut s2 = session("main", NetworkMode::Online, Some(key.clone()));
    let p2 = run_pass(&mut s2);
    let stats2 = s2.stats();
    println!(
        "== pass 2 (online, same cache): requests {}, bytes received {}, files downloaded {}",
        stats2.requests, stats2.bytes_received, stats2.files_downloaded
    );
    assert_eq!(
        stats2.requests, 0,
        "a second online run must download nothing"
    );
    assert!(
        s2.ledger()
            .records
            .iter()
            .all(|r| r.cache_status == CacheStatus::Reused)
    );

    // ---------------------------------------------------------------- pass 3
    // Offline, and with no key at all: everything comes from the cache.
    let mut s3 = session("main", NetworkMode::Offline, None);
    let p3 = run_pass(&mut s3);
    println!(
        "== pass 3 (offline, no key): requests {}",
        s3.stats().requests
    );
    assert_eq!(s3.stats().requests, 0);
    for (name, p) in [("pass 2", &p2), ("pass 3 offline", &p3)] {
        assert_eq!(p.county, p1.county, "{name}: county");
        assert_eq!(p.tracts, p1.tracts, "{name}: tracts");
        assert_eq!(p.bgs, p1.bgs, "{name}: block groups");
        assert_eq!(p.acs_sf, p1.acs_sf, "{name}: ACS summary file");
        assert_eq!(p.acs_api, p1.acs_api, "{name}: ACS API");
        assert_eq!(p.lodes, p1.lodes, "{name}: LODES");
        assert_eq!(p.pums, p1.pums, "{name}: PUMS");
        assert_eq!(p.vt_households_api, p1.vt_households_api);
        assert_eq!(p.counties_total, p1.counties_total);
    }
    // The same ledger contents, apart from cache status.
    let mut l3 = s3.take_ledger();
    for rec in &mut l3.records {
        rec.cache_status = CacheStatus::Downloaded;
    }
    let mut l1 = ledger.clone();
    for rec in &mut l1.records {
        rec.cache_status = CacheStatus::Downloaded;
    }
    assert_eq!(l3.records, l1.records, "offline ledger records differ");
    println!("   CHECK offline results and ledger identical to pass 1");

    // A file missing from the cache is named in offline mode.
    let mut s4 = session("main", NetworkMode::Offline, None);
    let other = Region::new("Addison", [CountyFips::new("50", "001").unwrap()]).unwrap();
    let missing = s4
        .acs_tables(
            &other,
            &["B11001"],
            AcsOptions {
                range_requests: true,
                ..AcsOptions::default()
            },
        )
        .map(|_| ())
        .err();
    // The national file is cached, so Addison works offline too.
    assert!(missing.is_none(), "{missing:?}");
    let e = s4
        .tiger_boundaries(TigerLayer::BlockGroup, &other, YearChoice::Year(2019))
        .unwrap_err();
    println!(
        "   offline message for an uncached year: {}",
        e.to_string().lines().next().unwrap()
    );
    assert!(matches!(e, DataError::MissingFromCache { .. }));

    // ---------------------------------------------------------------- ranges
    // A separate cache with no national files: the range path.
    let t1 = Instant::now();
    let mut sr = session("range", NetworkMode::Online, None);
    let before = sr.stats();
    let acs_range = sr
        .acs_tables(&r, &MODEL_TABLES, AcsOptions::default())
        .unwrap();
    let after = sr.stats();
    let range_cells = assert_same_acs(
        &acs_range,
        &p1.acs_sf,
        "range extract vs full national file",
    );
    let extracts = sr
        .ledger()
        .records
        .iter()
        .filter(|r| r.extract_of.is_some())
        .count();
    let full_bytes: u64 = ledger
        .records_for("acs5-sf-")
        .filter(|r| !r.dataset_id.ends_with("extract"))
        .map(|r| r.size_bytes)
        .sum();
    println!(
        "== range path: {} requests, {} bytes received ({:.2} MB) in {:.1} s, {} tables by extract; full national files total {} bytes ({:.1} MB)",
        after.requests - before.requests,
        after.bytes_received - before.bytes_received,
        (after.bytes_received - before.bytes_received) as f64 / 1e6,
        t1.elapsed().as_secs_f64(),
        extracts,
        full_bytes,
        full_bytes as f64 / 1e6
    );
    for t in &acs_range.tables {
        println!("   {}: {}", t.table_id, t.obtained_by);
        assert_eq!(t.obtained_by, "summary file, byte-range extract");
    }
    println!("   CHECK range extract vs full national file: {range_cells} cells identical");
    let rl = sr.take_ledger();
    assert!(rl.verify(sr.cache()).iter().all(|v| v.ok));
    for rec in rl.records.iter().filter(|r| r.extract_of.is_some()).take(1) {
        let x = rec.extract_of.as_ref().unwrap();
        println!(
            "   extract record example: {} from {} ({} ranges, source {} bytes)",
            rec.cache_path,
            x.source_url,
            x.byte_ranges.len(),
            x.source_size_bytes
        );
    }
}

#[test]
fn api_path_without_key_fails_clearly_and_sends_nothing() {
    let dir = std::env::temp_dir().join(format!("tm-data-nokey-{}", std::process::id()));
    let mut s = DataSession::new(SessionOptions::new(&dir)).unwrap();
    let opts = AcsOptions {
        source: AcsSource::CensusApi,
        ..AcsOptions::default()
    };
    let e = s.acs_tables(&region(), &["B11001"], opts).unwrap_err();
    assert!(matches!(e, DataError::NoApiKey));
    assert!(e.to_string().contains("CENSUS_API_KEY"));
    assert_eq!(s.stats().requests, 0);
    std::fs::remove_dir_all(&dir).ok();
}

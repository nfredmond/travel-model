//! 2020 Census redistricting data (Public Law 94-171), table P5: group
//! quarters population by major group quarters type, for the region's
//! block groups. Population synthesis uses it for people in noninstitutional
//! group quarters (college dormitories, military quarters, and other
//! noninstitutional facilities), the way MTC's Travel Model One population
//! synthesis does with decennial table P43 / P5 counts.
//!
//! The ACS publishes no group quarters table by type for block groups, so
//! this is the only public block-group source by type. It counts April 1,
//! 2020, residents; it is not updated between censuses.
//!
//! **Files.** One zip per state, `<st>2020.pl.zip`, under
//! `www2.census.gov/programs-surveys/decennial/2020/data/01-Redistricting_File--PL_94-171/<State_Name>/`
//! (Vermont 3,474,558 bytes, California 79,627,235 bytes; checked
//! 2026-11-15). Inside are pipe-delimited files with no header row:
//! - the geographic header `<st>geo2020.pl`: 97 fields; field 3 `SUMLEV`,
//!   field 8 `LOGRECNO`, field 9 `GEOID` (for example
//!   `1500000US500070001001`), field 91 `POP100`;
//! - segment 3, `<st>000032020.pl`: `FILEID`, `STUSAB`, `CHARITER`, `CIFSN`,
//!   `LOGRECNO`, then `P0050001` to `P0050010`.
//!
//! Field positions are from the Census Bureau's R import script
//! (`2020PL_R_import_scripts.zip`, `pl_all_4_2020_dar.r`) in
//! `www2.census.gov/programs-surveys/decennial/rdo/about/2020-census-program/Phase3/SupportMaterials/`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader};

use serde::{Deserialize, Serialize};

use crate::county_change::{CodeCrosswalk, with_crosswalk};
use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta};
use crate::region::{Region, StateFips};
use crate::session::{DataSession, FileSpec};

const PL_ROOT: &str = "https://www2.census.gov/programs-surveys/decennial/2020/data/01-Redistricting_File--PL_94-171/";

/// Table P5 for one block group, plus its total population (`POP100`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupQuartersRow {
    /// 12-digit block-group GEOID.
    pub geoid: String,
    /// Total population, April 1, 2020 (`POP100`).
    pub total_population: i64,
    /// P0050001: people in group quarters.
    pub gq_total: i64,
    /// P0050002: institutionalized population (correctional facilities,
    /// juvenile facilities, nursing facilities, other institutional).
    pub institutional: i64,
    /// P0050003: correctional facilities for adults.
    #[serde(default)]
    pub correctional: i64,
    /// P0050004: juvenile facilities.
    #[serde(default)]
    pub juvenile: i64,
    /// P0050005: nursing facilities and skilled-nursing facilities.
    #[serde(default)]
    pub nursing: i64,
    /// P0050006: other institutional facilities.
    #[serde(default)]
    pub other_institutional: i64,
    /// P0050007: noninstitutionalized population.
    pub noninstitutional: i64,
    /// P0050008: college or university student housing.
    pub college: i64,
    /// P0050009: military quarters.
    pub military: i64,
    /// P0050010: other noninstitutional facilities.
    pub other_noninstitutional: i64,
}

/// P5 for the region's block groups, keyed by 12-digit GEOID.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupQuarters2020 {
    pub block_groups: BTreeMap<String, GroupQuartersRow>,
}

fn lines_of(r: impl BufRead) -> impl Iterator<Item = std::io::Result<String>> {
    r.split(b'\n').map(|l| {
        l.map(|b| {
            String::from_utf8_lossy(&b)
                .trim_end_matches('\r')
                .to_string()
        })
    })
}

/// Reads block-group rows (summary level 150) from a geographic header and
/// segment 3, keeping block groups whose 5-digit county GEOID passes `keep`.
pub fn parse_pl_group_quarters(
    geo: impl BufRead,
    segment3: impl BufRead,
    file: &str,
    keep: impl Fn(&str) -> bool,
) -> Result<GroupQuarters2020> {
    parse_pl_rows(geo, segment3, file, None, keep)
}

/// Reads block rows (summary level 750) from a geographic header and
/// segment 3, converts each block's 2020 code to its current code with
/// `xw`, and sums the blocks to current block groups, keeping block groups
/// whose current 5-digit county GEOID passes `keep`.
///
/// This is how a state whose county codes changed after 2020 is read: the
/// file's block-group rows carry 2020 county codes, and a 2020 block group
/// can lie in two current counties, so the block groups are built from
/// blocks. The blocks of a block group add up to its row (Connecticut:
/// 108,002 people in group quarters either way, read 2026-11-15).
pub fn parse_pl_group_quarters_from_blocks(
    geo: impl BufRead,
    segment3: impl BufRead,
    file: &str,
    xw: &CodeCrosswalk,
    keep: impl Fn(&str) -> bool,
) -> Result<GroupQuarters2020> {
    parse_pl_rows(geo, segment3, file, Some(xw), keep)
}

/// The shared reader. With `blocks`, block rows are converted and summed to
/// current block groups; without, block-group rows are read as published.
fn parse_pl_rows(
    geo: impl BufRead,
    segment3: impl BufRead,
    file: &str,
    blocks: Option<&CodeCrosswalk>,
    keep: impl Fn(&str) -> bool,
) -> Result<GroupQuarters2020> {
    let (sumlev, prefix, what) = match blocks {
        Some(_) => ("750", "7500000US", "block"),
        None => ("150", "1500000US", "block group"),
    };
    // LOGRECNO -> (block-group GEOID, POP100)
    let mut wanted: BTreeMap<String, (String, i64)> = BTreeMap::new();
    for (i, line) in lines_of(geo).enumerate() {
        let line = line.map_err(|e| DataError::parse(file, e.to_string()))?;
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('|').collect();
        if f.len() != 97 {
            return Err(DataError::parse(
                file,
                format!(
                    "geographic header line {} has {} fields, expected 97",
                    i + 1,
                    f.len()
                ),
            ));
        }
        if f[2] != sumlev {
            continue;
        }
        let geoid = f[8].strip_prefix(prefix).ok_or_else(|| {
            DataError::parse(
                file,
                format!("line {}: GEOID {:?} is not a {what}", i + 1, f[8]),
            )
        })?;
        // A block's block group is the first 12 digits of its current code.
        let current;
        let geoid = match blocks {
            Some(xw) => {
                current = xw
                    .block(geoid)
                    .map_err(|e| DataError::parse(file, format!("line {}: {e}", i + 1)))?;
                if current.len() != 15 || !current.is_char_boundary(12) {
                    continue;
                }
                &current[..12]
            }
            None => geoid,
        };
        if geoid.len() != 12 || !keep(&geoid[..5]) {
            continue;
        }
        let pop: i64 = f[90].trim().parse().map_err(|_| {
            DataError::parse(
                file,
                format!("line {}: POP100 {:?} is not a number", i + 1, f[90]),
            )
        })?;
        wanted.insert(f[7].to_string(), (geoid.to_string(), pop));
    }
    let mut out = GroupQuarters2020::default();
    let mut matched = 0usize;
    for (i, line) in lines_of(segment3).enumerate() {
        let line = line.map_err(|e| DataError::parse(file, e.to_string()))?;
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('|').collect();
        if f.len() != 15 {
            return Err(DataError::parse(
                file,
                format!(
                    "segment 3 line {} has {} fields, expected 15",
                    i + 1,
                    f.len()
                ),
            ));
        }
        let Some((geoid, pop)) = wanted.get(f[4]) else {
            continue;
        };
        let v = |k: usize| -> Result<i64> {
            f[4 + k].trim().parse().map_err(|_| {
                DataError::parse(
                    file,
                    format!("segment 3 line {}: P005{k:04} {:?}", i + 1, f[4 + k]),
                )
            })
        };
        let row = GroupQuartersRow {
            geoid: geoid.clone(),
            total_population: *pop,
            gq_total: v(1)?,
            institutional: v(2)?,
            correctional: v(3)?,
            juvenile: v(4)?,
            nursing: v(5)?,
            other_institutional: v(6)?,
            noninstitutional: v(7)?,
            college: v(8)?,
            military: v(9)?,
            other_noninstitutional: v(10)?,
        };
        if row.institutional + row.noninstitutional != row.gq_total
            || row.correctional + row.juvenile + row.nursing + row.other_institutional
                != row.institutional
            || row.college + row.military + row.other_noninstitutional != row.noninstitutional
        {
            return Err(DataError::parse(
                file,
                match blocks {
                    Some(_) => format!(
                        "block record {} of block group {geoid}: the P5 categories do not add up to their totals",
                        f[4]
                    ),
                    None => format!(
                        "block group {geoid}: the P5 categories do not add up to their totals"
                    ),
                },
            ));
        }
        matched += 1;
        // One row per block group as published; one per block when summing.
        let sum = out
            .block_groups
            .entry(geoid.clone())
            .or_insert_with(|| GroupQuartersRow {
                geoid: geoid.clone(),
                ..GroupQuartersRow::default()
            });
        sum.total_population += row.total_population;
        sum.gq_total += row.gq_total;
        sum.institutional += row.institutional;
        sum.correctional += row.correctional;
        sum.juvenile += row.juvenile;
        sum.nursing += row.nursing;
        sum.other_institutional += row.other_institutional;
        sum.noninstitutional += row.noninstitutional;
        sum.college += row.college;
        sum.military += row.military;
        sum.other_noninstitutional += row.other_noninstitutional;
    }
    if matched != wanted.len() {
        return Err(DataError::parse(
            file,
            format!(
                "{} {what}s in the geographic header, but segment 3 has rows for {matched}",
                wanted.len()
            ),
        ));
    }
    Ok(out)
}

fn state_spec(st: &StateFips) -> FileSpec {
    let u = st.usps_lower();
    let file_name = format!("{u}2020.pl.zip");
    FileSpec {
        dataset_id: format!("dec2020-pl-{u}"),
        url: format!("{PL_ROOT}{}/{file_name}", st.name().replace(' ', "_")),
        file_name,
        with_key: false,
        expect: Expect::Data,
        label: format!("2020 Census redistricting data, {}", st.name()),
        meta: DatasetMeta {
            title: format!(
                "2020 Census State Redistricting Data (Public Law 94-171) Summary File, {}",
                st.name()
            ),
            publisher: CENSUS_PUBLISHER.into(),
            license: CENSUS_TERMS.into(),
            attribution: "Source: U.S. Census Bureau, 2020 Census Redistricting Data (Public Law 94-171), \
                          Table P5, Group Quarters Population by Major Group Quarters Type."
                .into(),
            vintage: "2020".into(),
            vintage_method: "2020 Census (April 1, 2020); redistricting data are published once per decennial census"
                .into(),
        },
        checksum: None,
    }
}

impl DataSession {
    /// 2020 Census table P5 (group quarters population by major type) for
    /// every block group in the region.
    ///
    /// The file is coded with 2020 counties. A state whose county codes
    /// changed after 2020 is read block by block and summed to the current
    /// block groups (see [`parse_pl_group_quarters_from_blocks`]).
    pub fn group_quarters_2020(&mut self, region: &Region) -> Result<GroupQuarters2020> {
        let counties: BTreeSet<String> = region.counties().map(|c| c.geoid()).collect();
        let states = region.states();
        let specs: Vec<FileSpec> = states.iter().map(state_spec).collect();
        let files = self.ensure_files(&specs);
        let (files, xw) = with_crosswalk(files, self.code_crosswalk(region))?;
        let mut out = GroupQuarters2020::default();
        for (st, file) in states.iter().zip(&files) {
            let path = &file.path;
            let name = path.display().to_string();
            let open = || -> Result<zip::ZipArchive<BufReader<File>>> {
                let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
                zip::ZipArchive::new(BufReader::new(f))
                    .map_err(|e| DataError::parse(&name, e.to_string()))
            };
            let u = st.usps_lower();
            let (geo_name, seg_name) = (format!("{u}geo2020.pl"), format!("{u}000032020.pl"));
            let mut z1 = open()?;
            let geo = z1
                .by_name(&geo_name)
                .map_err(|e| DataError::parse(&name, format!("{geo_name}: {e}")))?;
            let mut z2 = open()?;
            let seg = z2
                .by_name(&seg_name)
                .map_err(|e| DataError::parse(&name, format!("{seg_name}: {e}")))?;
            let part = parse_pl_rows(
                BufReader::with_capacity(1 << 20, geo),
                BufReader::with_capacity(1 << 20, seg),
                &name,
                xw.covers(st.code()).then_some(&xw),
                |c| counties.contains(c),
            )?;
            out.block_groups.extend(part.block_groups);
        }
        for c in &counties {
            if !out.block_groups.keys().any(|g| g.starts_with(c.as_str())) {
                return Err(DataError::Invalid(format!(
                    "The 2020 Census redistricting file has no block groups for county {c}"
                )));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo_line(sumlev: &str, logrec: &str, geoid: &str, pop: &str) -> String {
        let mut f = vec![""; 97];
        f[0] = "PLST";
        f[1] = "VT";
        f[2] = sumlev;
        f[7] = logrec;
        f[8] = geoid;
        f[90] = pop;
        f.join("|")
    }

    #[test]
    fn reads_block_group_rows() {
        let geo = [
            geo_line("040", "0000001", "0400000US50", "643077"),
            geo_line("150", "0000557", "1500000US500070001001", "1826"),
            geo_line("150", "0000558", "1500000US500070001002", "1320"),
            geo_line("150", "0000600", "1500000US500010001001", "900"),
        ]
        .join("\r\n");
        let seg = "PLST|VT|000|03|0000001|24901|5044|1219|166|3608|51|19857|16195|0|3662\r\n\
                   PLST|VT|000|03|0000557|120|20|0|0|20|0|100|90|0|10\r\n\
                   PLST|VT|000|03|0000558|0|0|0|0|0|0|0|0|0|0\r\n\
                   PLST|VT|000|03|0000600|5|5|5|0|0|0|0|0|0|0\r\n";
        let g =
            parse_pl_group_quarters(geo.as_bytes(), seg.as_bytes(), "t", |c| c == "50007").unwrap();
        assert_eq!(g.block_groups.len(), 2);
        let r = &g.block_groups["500070001001"];
        assert_eq!(r.total_population, 1826);
        assert_eq!(
            (r.gq_total, r.institutional, r.noninstitutional),
            (120, 20, 100)
        );
        assert_eq!(
            (r.college, r.military, r.other_noninstitutional),
            (90, 0, 10)
        );
        // Institutional residents by type: P0050003 to P0050006.
        assert_eq!(
            (r.correctional, r.juvenile, r.nursing, r.other_institutional),
            (0, 0, 20, 0)
        );
        let prison = seg.replace("|120|20|0|0|20|0|100", "|120|20|12|3|4|1|100");
        let g2 = parse_pl_group_quarters(geo.as_bytes(), prison.as_bytes(), "t", |c| c == "50007")
            .unwrap();
        let r2 = &g2.block_groups["500070001001"];
        assert_eq!(
            (
                r2.correctional,
                r2.juvenile,
                r2.nursing,
                r2.other_institutional
            ),
            (12, 3, 4, 1)
        );
        // Institutional types that do not add up to the institutional total
        // are refused.
        let bad_inst = seg.replace("|120|20|0|0|20|0|100", "|120|20|0|0|19|0|100");
        assert!(
            parse_pl_group_quarters(geo.as_bytes(), bad_inst.as_bytes(), "t", |c| c == "50007")
                .is_err()
        );

        // Categories that do not add up are refused.
        let bad = seg.replace("|100|90|0|10", "|100|91|0|10");
        assert!(
            parse_pl_group_quarters(geo.as_bytes(), bad.as_bytes(), "t", |c| c == "50007").is_err()
        );
        // A block group with no segment 3 row is refused.
        let missing: String = seg.lines().take(2).map(|l| format!("{l}\n")).collect();
        assert!(
            parse_pl_group_quarters(geo.as_bytes(), missing.as_bytes(), "t", |c| c == "50007")
                .is_err()
        );
        // A short geographic header line is refused.
        assert!(
            parse_pl_group_quarters("PLST|VT|150".as_bytes(), seg.as_bytes(), "t", |_| true)
                .is_err()
        );
    }

    #[test]
    fn a_changed_state_is_summed_from_blocks_to_current_block_groups() {
        let xw = crate::county_change::tests::sample();
        // As published: block groups and blocks under the former counties.
        let geo = [
            geo_line("040", "0000001", "0400000US09", "100"),
            geo_line("150", "0000010", "1500000US090159001001", "30"),
            geo_line("150", "0000011", "1500000US090139002001", "3"),
            geo_line("750", "0000020", "7500000US090159001001000", "10"),
            geo_line("750", "0000021", "7500000US090159001001001", "20"),
            geo_line("750", "0000022", "7500000US090139002001000", "3"),
            geo_line("750", "0000023", "7500000US090159003001000", "67"),
        ]
        .join("\r\n");
        let seg = "PLST|CT|000|03|0000001|9|4|0|0|4|0|5|5|0|0\r\n\
                   PLST|CT|000|03|0000010|7|2|0|0|2|0|5|5|0|0\r\n\
                   PLST|CT|000|03|0000011|2|2|0|0|2|0|0|0|0|0\r\n\
                   PLST|CT|000|03|0000020|6|1|0|0|1|0|5|5|0|0\r\n\
                   PLST|CT|000|03|0000021|1|1|0|0|1|0|0|0|0|0\r\n\
                   PLST|CT|000|03|0000022|2|2|0|0|2|0|0|0|0|0\r\n\
                   PLST|CT|000|03|0000023|0|0|0|0|0|0|0|0|0|0\r\n";
        let g =
            parse_pl_group_quarters_from_blocks(geo.as_bytes(), seg.as_bytes(), "t", &xw, |c| {
                c == "09150"
            })
            .unwrap();
        let keys: Vec<&str> = g.block_groups.keys().map(String::as_str).collect();
        assert_eq!(keys, ["091509001001", "091509002001"]);
        // Two blocks of one block group add up to its published row.
        let r = &g.block_groups["091509001001"];
        assert_eq!(r.geoid, "091509001001");
        assert_eq!(r.total_population, 30);
        assert_eq!(
            (
                r.gq_total,
                r.institutional,
                r.nursing,
                r.noninstitutional,
                r.college
            ),
            (7, 2, 2, 5, 5)
        );
        // A block group from another former county, in the same planning region.
        let r = &g.block_groups["091509002001"];
        assert_eq!((r.total_population, r.gq_total, r.nursing), (3, 2, 2));
        // The rest of former county 09015 belongs to the planning region
        // next door.
        let next =
            parse_pl_group_quarters_from_blocks(geo.as_bytes(), seg.as_bytes(), "t", &xw, |c| {
                c == "09180"
            })
            .unwrap();
        assert_eq!(next.block_groups["091809003001"].total_population, 67);

        // Read as published, the planning region has no block group: the
        // failure the crosswalk was written for.
        let as_published =
            parse_pl_group_quarters(geo.as_bytes(), seg.as_bytes(), "t", |c| c == "09150").unwrap();
        assert!(as_published.block_groups.is_empty());

        // A block with no segment 3 row is refused.
        let missing: String = seg
            .lines()
            .filter(|l| !l.contains("|0000021|"))
            .map(|l| format!("{l}\n"))
            .collect();
        let e = parse_pl_group_quarters_from_blocks(
            geo.as_bytes(),
            missing.as_bytes(),
            "t",
            &xw,
            |c| c == "09150",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("3 blocks in the geographic header, but segment 3 has rows for 2"),
            "{e}"
        );
        // A block the crosswalk does not list is refused.
        let unknown = geo.replace("090159001001001", "090159001001999");
        assert!(
            parse_pl_group_quarters_from_blocks(
                unknown.as_bytes(),
                seg.as_bytes(),
                "t",
                &xw,
                |c| c == "09150"
            )
            .is_err()
        );
    }

    #[test]
    fn state_urls() {
        let s = state_spec(&StateFips::new("50").unwrap());
        assert_eq!(
            s.url,
            "https://www2.census.gov/programs-surveys/decennial/2020/data/01-Redistricting_File--PL_94-171/Vermont/vt2020.pl.zip"
        );
        let s = state_spec(&StateFips::new("11").unwrap());
        assert!(
            s.url.contains("/District_of_Columbia/dc2020.pl.zip"),
            "{}",
            s.url
        );
    }
}

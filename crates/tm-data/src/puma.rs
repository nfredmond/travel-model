//! Census tract to Public Use Microdata Area (PUMA) relationships, from the
//! Census Bureau's 2020 relationship file. Population synthesis uses it to
//! find the PUMS records (coded by PUMA) that can stand in for each block
//! group: a block group belongs to the PUMA of its tract.
//!
//! The 2020 file covers 2020 PUMAs, which the ACS PUMS uses from the 2022
//! data year on and, for every record, in the 2020 to 2024 five-year file
//! ("PUMA: Public use microdata area code (PUMA) based on 2020 Census
//! definition", PUMS 2020-2024 data dictionary, March 5, 2026). A PUMS file
//! whose records use 2010 PUMAs does not match this file; the caller checks
//! that every PUMA it needs is present in the PUMS records.
//!
//! The file has no year folder to discover: the next one will follow the
//! 2030 Census. Its URL, layout, and size were checked on 2026-11-15
//! (1,709,076 bytes, Last-Modified 2022-08-18, header
//! `STATEFP,COUNTYFP,TRACTCE,PUMA5CE`, UTF-8 with a byte-order mark).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::county_change::{CodeCrosswalk, with_crosswalk};
use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta, Severity};
use crate::region::Region;
use crate::session::{DataSession, FileSpec};

/// The relationship file for 2020 tracts and 2020 PUMAs.
pub const TRACT_PUMA_2020_URL: &str =
    "https://www2.census.gov/geo/docs/maps-data/data/rel2020/2020_Census_Tract_to_2020_PUMA.txt";

/// Tract to PUMA lookups for a region.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TractPuma {
    /// PUMA definition year (2020).
    pub puma_vintage: u16,
    /// 11-digit tract GEOID (state, county, tract) to 5-digit PUMA code.
    /// Only the region's tracts.
    pub tract_to_puma: BTreeMap<String, String>,
}

impl TractPuma {
    /// The PUMA of a tract, by 11-digit GEOID.
    pub fn puma_of_tract(&self, tract_geoid: &str) -> Option<&str> {
        self.tract_to_puma.get(tract_geoid).map(String::as_str)
    }

    /// The PUMA of a block group, by 12-digit GEOID (its first 11 digits
    /// are the tract).
    pub fn puma_of_block_group(&self, bg_geoid: &str) -> Option<&str> {
        bg_geoid.get(..11).and_then(|t| self.puma_of_tract(t))
    }

    /// Distinct `(state FIPS, PUMA)` pairs in the region, sorted.
    pub fn pumas(&self) -> BTreeSet<(String, String)> {
        self.tract_to_puma
            .iter()
            .map(|(t, p)| (t[..2].to_string(), p.clone()))
            .collect()
    }
}

/// Parses the relationship file, keeping tracts whose 5-digit county GEOID
/// passes `keep`. Every line must have four fields of the right widths.
pub fn parse_tract_puma(
    text: &str,
    file: &str,
    keep: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DataError::parse(file, "the file is empty"))?;
    let cols: Vec<&str> = header.trim().split(',').map(str::trim).collect();
    if cols != ["STATEFP", "COUNTYFP", "TRACTCE", "PUMA5CE"] {
        return Err(DataError::parse(
            file,
            format!("unexpected header {header:?}; expected STATEFP,COUNTYFP,TRACTCE,PUMA5CE"),
        ));
    }
    let mut out = BTreeMap::new();
    for (i, line) in lines.enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        let ok = f.len() == 4
            && f[0].len() == 2
            && f[1].len() == 3
            && f[2].len() == 6
            && f[3].len() == 5
            && f.iter().all(|s| s.bytes().all(|b| b.is_ascii_digit()));
        if !ok {
            return Err(DataError::parse(
                file,
                format!(
                    "line {} is not STATEFP,COUNTYFP,TRACTCE,PUMA5CE: {line:?}",
                    i + 2
                ),
            ));
        }
        let county = format!("{}{}", f[0], f[1]);
        if !keep(&county) {
            continue;
        }
        let tract = format!("{county}{}", f[2]);
        if let Some(prev) = out.insert(tract.clone(), f[3].to_string())
            && prev != f[3]
        {
            return Err(DataError::parse(
                file,
                format!("tract {tract} is listed in two PUMAs ({prev} and {})", f[3]),
            ));
        }
    }
    Ok(out)
}

/// The tract to PUMA lookup for a set of current counties, by current
/// tract GEOID, with a note for each tract that needed a choice.
///
/// The file lists 2020 tracts under 2020 counties. Where a state's county
/// codes changed after 2020, `xw` names the 2020 tracts each current tract's
/// blocks come from, and the current tract takes the PUMA of the 2020 tract
/// that most of its blocks come from (the lower tract code when two are
/// equal). In Connecticut 883 of the 884 current tracts have one PUMA. The
/// exception, water tract 09130990100, holds blocks of two former counties'
/// water tracts and no residents (read 2026-11-15).
pub fn region_tract_puma(
    text: &str,
    file: &str,
    counties: &BTreeSet<String>,
    xw: &CodeCrosswalk,
) -> Result<(BTreeMap<String, String>, Vec<String>)> {
    // Every tract of a converted state is read: its 2020 counties are not
    // the region's county codes.
    let listed = parse_tract_puma(text, file, |c| counties.contains(c) || xw.covers(c))?;
    let mut out = BTreeMap::new();
    let mut notes = Vec::new();
    for c in counties.iter().filter(|c| xw.covers(c)) {
        for (tract, sources) in xw.tracts_2020(c) {
            let mut pumas: Vec<(&str, &str, u32)> = Vec::new();
            for (from, blocks) in &sources {
                let puma = listed.get(from).ok_or_else(|| {
                    DataError::parse(
                        file,
                        format!(
                            "2020 tract {from}, which holds blocks of current tract {tract}, is not in the file"
                        ),
                    )
                })?;
                pumas.push((from, puma, *blocks));
            }
            let Some(&(_, puma, _)) = pumas.first() else {
                continue;
            };
            if pumas.iter().any(|(_, p, _)| *p != puma) {
                let parts: Vec<String> = pumas
                    .iter()
                    .map(|(from, p, n)| format!("{n} from 2020 tract {from} in PUMA {p}"))
                    .collect();
                notes.push(format!(
                    "Tract {tract} holds 2020 blocks of tracts in different PUMAs ({}). It takes PUMA {puma}, \
                     where most of its blocks are.",
                    parts.join(", ")
                ));
            }
            out.insert(tract, puma.to_string());
        }
    }
    out.extend(listed.into_iter().filter(|(t, _)| !xw.covers(t)));
    Ok((out, notes))
}

impl DataSession {
    /// Tract to PUMA lookups (2020 PUMAs) for every tract in the region, by
    /// current tract GEOID. Fails if a county of the region has no tracts in
    /// the file. A state whose county codes changed after 2020 is matched
    /// through [`DataSession::code_crosswalk`].
    pub fn tract_puma(&mut self, region: &Region) -> Result<TractPuma> {
        let spec = FileSpec {
            dataset_id: "census-rel-tract-puma".into(),
            file_name: "2020_Census_Tract_to_2020_PUMA.txt".into(),
            url: TRACT_PUMA_2020_URL.into(),
            with_key: false,
            expect: Expect::Data,
            label: "Census tract to PUMA relationship file (2020)".into(),
            meta: DatasetMeta {
                title: "2020 Census Tract to 2020 Public Use Microdata Area (PUMA) relationship file".into(),
                publisher: CENSUS_PUBLISHER.into(),
                license: CENSUS_TERMS.into(),
                attribution: "Source: U.S. Census Bureau, 2020 Census Tract to 2020 PUMA Relationship File.".into(),
                vintage: "2020".into(),
                vintage_method: "2020 PUMAs, the definition the ACS PUMS uses for every record in the 2020 to 2024 \
                                 five-year file; the relationship file is published once per decennial census, so \
                                 there is no newer year to discover"
                    .into(),
            },
            checksum: None,
        };
        let f = self.ensure_files(&[spec]);
        let (f, xw) = with_crosswalk(f, self.code_crosswalk(region))?;
        let text =
            std::fs::read_to_string(&f[0].path).map_err(|e| DataError::io(&f[0].path, &e))?;
        let counties: BTreeSet<String> = region.counties().map(|c| c.geoid()).collect();
        let (map, notes) =
            region_tract_puma(&text, "2020_Census_Tract_to_2020_PUMA.txt", &counties, &xw)?;
        for n in notes {
            self.add_notice("census-rel-tract-puma", Severity::Info, n);
        }
        for c in &counties {
            if !map.keys().any(|t| t.starts_with(c.as_str())) {
                return Err(DataError::Invalid(format!(
                    "County {c} has no tracts in the 2020 tract to PUMA relationship file"
                )));
            }
        }
        Ok(TractPuma {
            puma_vintage: 2020,
            tract_to_puma: map,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "\u{feff}STATEFP,COUNTYFP,TRACTCE,PUMA5CE\r\n\
        50,001,960100,00400\r\n\
        50,007,000100,00100\r\n\
        50,007,000200,00100\r\n\
        50,007,003300,00200\r\n\
        50,009,950100,00300\r\n";

    #[test]
    fn parses_and_filters_by_county() {
        let m = parse_tract_puma(TEXT, "t", |c| c == "50007").unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m["50007000100"], "00100");
        assert_eq!(m["50007003300"], "00200");
        let tp = TractPuma {
            puma_vintage: 2020,
            tract_to_puma: m,
        };
        assert_eq!(tp.puma_of_block_group("500070033002"), Some("00200"));
        assert_eq!(tp.puma_of_block_group("500019601001"), None);
        assert_eq!(tp.puma_of_block_group("5000"), None);
        let p: Vec<_> = tp.pumas().into_iter().collect();
        assert_eq!(
            p,
            vec![
                ("50".to_string(), "00100".to_string()),
                ("50".to_string(), "00200".to_string())
            ]
        );
    }

    /// The file as published: Connecticut under its former counties.
    const CT_TEXT: &str = "STATEFP,COUNTYFP,TRACTCE,PUMA5CE\n\
        09,007,990100,20500\n\
        09,011,990100,20401\n\
        09,013,900200,20301\n\
        09,015,900100,20301\n\
        09,015,900300,20401\n\
        50,007,000100,00100\n";

    fn counties(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn a_state_with_changed_county_codes_is_matched_through_the_crosswalk() {
        let xw = crate::county_change::tests::sample();
        // A planning region takes tracts of two former counties, and leaves
        // the rest of a former county to the planning region next door.
        let (m, notes) =
            region_tract_puma(CT_TEXT, "t", &counties(&["09150", "50007"]), &xw).unwrap();
        let got: Vec<(&str, &str)> = m.iter().map(|(t, p)| (t.as_str(), p.as_str())).collect();
        assert_eq!(
            got,
            [
                ("09150900100", "20301"),
                ("09150900200", "20301"),
                ("50007000100", "00100")
            ]
        );
        assert!(notes.is_empty(), "{notes:?}");
        // The keys are current tracts, so a current block group finds its PUMA.
        let tp = TractPuma {
            puma_vintage: 2020,
            tract_to_puma: m,
        };
        assert_eq!(tp.puma_of_block_group("091509002001"), Some("20301"));
        assert_eq!(tp.puma_of_block_group("090139002001"), None);

        // Without the crosswalk the planning region matches no line of the
        // file: the failure the crosswalk was written for.
        let (m, _) =
            region_tract_puma(CT_TEXT, "t", &counties(&["09150"]), &CodeCrosswalk::none()).unwrap();
        assert!(m.is_empty());
    }

    #[test]
    fn a_tract_with_blocks_of_two_pumas_takes_the_one_with_most_blocks() {
        let xw = crate::county_change::tests::sample();
        // Water tract 09130990100: two blocks from 09007 (PUMA 20500), one
        // from 09011 (PUMA 20401).
        let (m, notes) = region_tract_puma(CT_TEXT, "t", &counties(&["09130"]), &xw).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m["09130990100"], "20500");
        assert_eq!(notes.len(), 1);
        assert_eq!(
            notes[0],
            "Tract 09130990100 holds 2020 blocks of tracts in different PUMAs (2 from 2020 tract 09007990100 \
             in PUMA 20500, 1 from 2020 tract 09011990100 in PUMA 20401). It takes PUMA 20500, where most of \
             its blocks are."
        );
        // The other part of the same former tract, in another planning
        // region, keeps its own PUMA and needs no note.
        let (m, notes) = region_tract_puma(CT_TEXT, "t", &counties(&["09180"]), &xw).unwrap();
        assert_eq!(m["09180990100"], "20401");
        assert_eq!(m["09180900300"], "20401");
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_2020_tract_missing_from_the_file_is_an_error() {
        let xw = crate::county_change::tests::sample();
        let short = CT_TEXT.replace("09,013,900200,20301\n", "");
        let e = region_tract_puma(&short, "t", &counties(&["09150"]), &xw)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("2020 tract 09013900200, which holds blocks of current tract 09150900200"),
            "{e}"
        );
    }

    #[test]
    fn rejects_bad_layout_and_conflicts() {
        assert!(parse_tract_puma("STATE,COUNTY\n50,007\n", "t", |_| true).is_err());
        let short = "STATEFP,COUNTYFP,TRACTCE,PUMA5CE\n50,007,0001,00100\n";
        assert!(parse_tract_puma(short, "t", |_| true).is_err());
        let twice = "STATEFP,COUNTYFP,TRACTCE,PUMA5CE\n50,007,000100,00100\n50,007,000100,00200\n";
        let e = parse_tract_puma(twice, "t", |_| true)
            .unwrap_err()
            .to_string();
        assert!(e.contains("two PUMAs"), "{e}");
        // The same line twice is harmless.
        let dup = "STATEFP,COUNTYFP,TRACTCE,PUMA5CE\n50,007,000100,00100\n50,007,000100,00100\n";
        assert_eq!(parse_tract_puma(dup, "t", |_| true).unwrap().len(), 1);
    }
}

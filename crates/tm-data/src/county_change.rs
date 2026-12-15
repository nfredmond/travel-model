//! County codes that changed after the 2020 Census, and the crosswalk that
//! puts a file coded with 2020 counties into the current codes.
//!
//! A region is a set of current county codes (the newest Gazetteer county
//! list). Block-group and tract boundaries, the ACS, and the NCES school
//! lists use the same codes. Files built on 2020 Census blocks keep the 2020
//! county codes whatever their release year. In every state but one the two
//! sets of codes are the same.
//!
//! **Connecticut.** The Census Bureau replaced Connecticut's eight counties
//! (09001 to 09015) with nine planning regions (09110 to 09190) as county
//! equivalents in 2022. Read from the live files on 2026-11-15:
//!
//! | Source | File | Codes |
//! |---|---|---|
//! | TIGER/Line 2026 block groups and tracts | `tl_2026_09_bg.zip` (2,717), `tl_2026_09_tract.zip` (884), dated 2026-10-06 | planning regions |
//! | ACS 5-year summary file | `acsdt5y2022-b11001.dat`, `acsdt5y2023-b11001.dat`, `acsdt5y2024-b11001.dat` | planning regions |
//! | ACS 5-year summary file, 2017 to 2021 | `acsdt5y2021-b11001.dat` | former counties |
//! | NCES public school locations 2024-25, Private School Survey 2023-24, IPEDS 2024 | `EDGE_GEOCODE_PUBLICSCH_2425.zip`, `pss2324_pu_csv.zip`, `HD2024.zip` | planning regions |
//! | TIGER/Line 2026 2020 blocks | `tl_2026_09_tabblock20.zip` (49,926 blocks), dated 2026-10-06 | former counties |
//! | 2020 redistricting file | `ct2020.pl.zip` (2,716 block groups, 49,926 blocks), dated 2021-08-12 | former counties |
//! | 2020 tract to PUMA file | `2020_Census_Tract_to_2020_PUMA.txt` (883 Connecticut tracts), dated 2022-08-18 | former counties |
//! | LODES 8.5, 2024 | `ct_wac_`, `ct_rac_`, `ct_od_main_`, `ct_od_aux_` files, dated 2026-10-14 | former counties |
//! | FHWA HPMS 2025 | `HPMS_FULL_CT_2025`, field `county_id` (1 to 15, and 1,121 sections with none) | former counties |
//! | ACS PUMS 2020 to 2024, household file | `csv_hct.zip`, dated 2026-03-05 | no county; the 25 2020 PUMAs 20100 to 20904, the codes in the tract to PUMA file |
//!
//! **The crosswalk.** The LODES block crosswalk (`ct_xwalk.csv.gz`, LODES
//! 8.5, data vintage 20261014_0725) has one row for each of the 49,926 2020
//! blocks, the same set as the TIGER/Line block file and the redistricting
//! file, and its `cty` column names the block's planning region. Eight
//! former counties split among nine planning regions, so the county cannot
//! be converted by a table of counties: Windham County (09015) lies in two
//! planning regions and the Northeastern Connecticut region (09150) takes
//! blocks from three former counties.
//!
//! **The rule.** A 2020 block keeps its tract, block group, and block
//! numbers and takes the current county's code: `090158150001000` (Chaplin,
//! formerly in Windham County) becomes `091508150001000`. Every tract and
//! block group named this way is in the TIGER/Line 2026 files (884 tracts,
//! 2,717 block groups, all matched). Block groups and tracts are then read
//! from the first 12 and 11 digits, as in every other state.
//!
//! The crosswalk's own `bgrp` column is not used. It names a block group
//! other than the block's own for 4 Connecticut blocks (228 residents in
//! 2020), all in the same planning region as their own block group, and for
//! 95 blocks in Vermont, where this app has always used the block's own
//! code. Connecticut is read the same way as every other state.
//!
//! **Two 2020 blocks with one current code.** The former counties numbered
//! their water tracts alike (9900 and 9901), and a planning region can hold
//! water blocks of two of them. One pair shares a code after the change:
//! `090079901000005` and `090119901000005` both become `091309901000005`.
//! Neither has land, residents, or housing in the block file, or a row in
//! the 2024 LODES files. Readers add such blocks together.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use flate2::read::GzDecoder;

use crate::error::{DataError, Result};
use crate::provenance::Severity;
use crate::region::{Region, StateFips};
use crate::session::DataSession;

/// A state whose current county codes are not its 2020 county codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountyChange {
    /// State FIPS code.
    pub state: &'static str,
    /// The year the Census Bureau began to use the current codes.
    pub since: u16,
    /// What changed, as a sentence without its final period.
    pub what: &'static str,
}

/// Every state with a county change since the 2020 Census. A state added
/// here is converted by every reader that calls
/// [`DataSession::code_crosswalk`]; nothing else names a state.
pub const COUNTY_CHANGES: [CountyChange; 1] = [CountyChange {
    state: "09",
    since: 2022,
    what: "The Census Bureau replaced Connecticut's eight counties (codes 09001 to 09015) with nine \
           planning regions (codes 09110 to 09190)",
}];

/// The county change for a state FIPS code, if it has one.
pub fn county_change(state_code: &str) -> Option<&'static CountyChange> {
    COUNTY_CHANGES.iter().find(|c| c.state == state_code)
}

/// Stops a request for a release that is coded by current counties from
/// its own year on (the ACS) when the year is before a county change in one
/// of the region's states: such a release lists the former counties, which
/// the region's current codes do not match. `release` names the release as
/// the subject of a sentence.
///
/// The ACS 5-year release that ends in 2021 lists Connecticut's eight
/// counties, and the releases that end in 2022 and 2023 list the nine
/// planning regions (read from `acsdt5y<year>-b11001.dat` on 2026-11-15).
pub fn check_release_uses_current_counties(
    region: &Region,
    release: &str,
    year: u16,
) -> Result<()> {
    for st in region.states() {
        if let Some(c) = county_change(st.code())
            && year < c.since
        {
            return Err(DataError::Invalid(format!(
                "{release} lists {} by its former county codes, and the region is named by the current ones. \
                 {} in {}. Use a release from {} or later.",
                st.name(),
                c.what,
                c.since,
                c.since
            )));
        }
    }
    Ok(())
}

/// Joins a reader's own files with the crosswalk it reads them through.
/// When the cache lacks some of each, one error lists them all, so a plan
/// of what to download sees the reader's files and the crosswalk in one
/// pass. Any other error is returned as it is and comes before a list of
/// missing files, the reader's own first: a region the crosswalk cannot
/// place is refused with the reason, not with a list of files to fetch.
pub(crate) fn with_crosswalk<T>(
    own: Result<T>,
    crosswalk: Result<CodeCrosswalk>,
) -> Result<(T, CodeCrosswalk)> {
    match (own, crosswalk) {
        (Ok(files), Ok(xw)) => Ok((files, xw)),
        (
            Err(DataError::MissingFromCache { mut items }),
            Err(DataError::MissingFromCache { items: more }),
        ) => {
            for item in more {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
            Err(DataError::MissingFromCache { items })
        }
        (Err(e @ DataError::MissingFromCache { .. }), Ok(_)) => Err(e),
        (Err(DataError::MissingFromCache { .. }), Err(e)) => Err(e),
        (Err(e), _) | (Ok(_), Err(e)) => Err(e),
    }
}

/// 2020 block codes to current codes, for the states of a region whose
/// county codes changed. Empty for every other region, where each code is
/// returned as given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeCrosswalk {
    /// State FIPS codes the crosswalk converts.
    states: BTreeSet<String>,
    /// 2020 block (15 digits) to current county (5 digits).
    block_county: BTreeMap<String, String>,
    /// Current block codes that more than one 2020 block takes, each with
    /// its 2020 blocks in code order.
    shared: BTreeMap<String, Vec<String>>,
    /// Current tract (11 digits) to the 2020 tracts its blocks come from,
    /// with the number of blocks from each.
    tract_sources: BTreeMap<String, BTreeMap<String, u32>>,
}

impl CodeCrosswalk {
    /// A crosswalk that converts nothing.
    pub fn none() -> Self {
        Self::default()
    }

    /// True when no state is converted.
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// True when the GEOID's state is one the crosswalk converts.
    pub fn covers(&self, geoid: &str) -> bool {
        !self.states.is_empty() && geoid.get(..2).is_some_and(|s| self.states.contains(s))
    }

    /// The number of 2020 blocks listed.
    pub fn block_count(&self) -> usize {
        self.block_county.len()
    }

    /// Adds one state's blocks: pairs of 2020 block (15 digits) and current
    /// county (5 digits), both in `state`. A block listed twice with two
    /// counties is refused.
    pub fn add_state(
        &mut self,
        state: &str,
        pairs: impl IntoIterator<Item = (String, String)>,
    ) -> Result<()> {
        let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
        for (block, county) in pairs {
            if !digits(&block, 15) || !block.starts_with(state) {
                return Err(DataError::Invalid(format!(
                    "{block:?} is not a 15-digit 2020 block code in state {state}"
                )));
            }
            if !digits(&county, 5) || !county.starts_with(state) {
                return Err(DataError::Invalid(format!(
                    "{county:?}, the current county of block {block}, is not a five-digit county code in state {state}"
                )));
            }
            if let Some(prev) = self.block_county.get(&block) {
                if *prev != county {
                    return Err(DataError::Invalid(format!(
                        "block {block} is listed in two current counties ({prev} and {county})"
                    )));
                }
                continue;
            }
            *self
                .tract_sources
                .entry(format!("{county}{}", &block[5..11]))
                .or_default()
                .entry(block[..11].to_string())
                .or_default() += 1;
            self.block_county.insert(block, county);
        }
        self.states.insert(state.to_string());
        // Current codes taken by more than one 2020 block. The map is in
        // 2020 code order, so each list is too.
        let mut by_current: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        for (block, county) in &self.block_county {
            by_current
                .entry(format!("{county}{}", &block[5..]))
                .or_default()
                .push(block);
        }
        self.shared = by_current
            .into_iter()
            .filter(|(_, v)| v.len() > 1)
            .map(|(k, v)| (k, v.into_iter().map(str::to_string).collect()))
            .collect();
        Ok(())
    }

    /// The current code of a 2020 block: the block's current county, then
    /// its 2020 tract and block numbers. A code in a state the crosswalk
    /// does not convert comes back as given. A block of a converted state
    /// that the crosswalk does not list is an error, because it cannot be
    /// placed in a current county.
    pub fn block<'a>(&self, block_2020: &'a str) -> Result<Cow<'a, str>> {
        if !self.covers(block_2020) {
            return Ok(Cow::Borrowed(block_2020));
        }
        match self.block_county.get(block_2020) {
            Some(county) => Ok(Cow::Owned(format!("{county}{}", &block_2020[5..]))),
            None => Err(DataError::Invalid(format!(
                "2020 block {block_2020:?} is not in the block crosswalk for state {}, so its current county is not known",
                &block_2020[..2]
            ))),
        }
    }

    /// Current block codes that more than one 2020 block takes, each with
    /// its 2020 blocks in code order. Readers add such blocks together.
    pub fn shared_codes(&self) -> &BTreeMap<String, Vec<String>> {
        &self.shared
    }

    /// True when the five-digit code is a 2020 county of a state the
    /// crosswalk converts.
    pub fn is_2020_county(&self, code: &str) -> bool {
        code.len() == 5
            && self
                .block_county
                .range(code.to_string()..)
                .next()
                .is_some_and(|(block, _)| block.starts_with(code))
    }

    /// What the planner is told when block codes in the region stand for
    /// more than one 2020 block. `None` when none does.
    pub fn shared_codes_notice(&self, region: &Region) -> Option<String> {
        let shared: Vec<String> = self
            .shared
            .iter()
            .filter(|(code, _)| region.contains_geoid(code))
            .map(|(code, from)| format!("{code} (2020 blocks {})", from.join(" and ")))
            .collect();
        (!shared.is_empty()).then(|| {
            format!(
                "Block codes in the region that stand for more than one 2020 block, because former counties \
                 numbered a tract and its blocks alike: {}. The 2020 population, housing, area, and jobs of \
                 those blocks are added together under the one code.",
                shared.join("; ")
            )
        })
    }

    /// The 2020 counties (five-digit codes, sorted) that hold a block of a
    /// current county. Empty for a county the crosswalk does not list.
    pub fn counties_2020(&self, current_county: &str) -> BTreeSet<String> {
        self.tracts_of(current_county)
            .flat_map(|(_, from)| from.keys().map(|t| t[..5].to_string()))
            .collect()
    }

    fn tracts_of<'a>(
        &'a self,
        current_county: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a BTreeMap<String, u32>)> + 'a {
        self.tract_sources
            .range(current_county.to_string()..)
            .take_while(move |(t, _)| t.starts_with(current_county))
    }

    /// The current tracts of a current county, each with the 2020 tracts
    /// its blocks come from, ordered by most blocks first and then by 2020
    /// tract code. All but a few tracts have one source.
    pub fn tracts_2020(&self, current_county: &str) -> Vec<(String, Vec<(String, u32)>)> {
        self.tracts_of(current_county)
            .map(|(t, from)| {
                let mut v: Vec<(String, u32)> = from.iter().map(|(k, n)| (k.clone(), *n)).collect();
                // Stable sort over a map already in code order: ties stay
                // in 2020 tract code order.
                v.sort_by_key(|(_, blocks)| std::cmp::Reverse(*blocks));
                (t.clone(), v)
            })
            .collect()
    }
}

/// Reads the 2020 block and current county columns (`tabblk2020`, `cty`) of
/// a LODES block crosswalk.
pub fn read_block_counties<R: Read>(
    mut rdr: csv::Reader<R>,
    file: &Path,
) -> Result<Vec<(String, String)>> {
    let name = file.display().to_string();
    let headers = rdr
        .headers()
        .map_err(|e| DataError::parse(&name, e.to_string()))?
        .clone();
    let col = |want: &str| {
        headers
            .iter()
            .position(|h| h == want)
            .ok_or_else(|| DataError::parse(&name, format!("no {want} column")))
    };
    let (c_block, c_county) = (col("tabblk2020")?, col("cty")?);
    let mut out = Vec::new();
    let mut rec = csv::StringRecord::new();
    while rdr
        .read_record(&mut rec)
        .map_err(|e| DataError::parse(&name, e.to_string()))?
    {
        let (Some(b), Some(c)) = (rec.get(c_block), rec.get(c_county)) else {
            return Err(DataError::parse(
                &name,
                format!("row {} is short", out.len() + 2),
            ));
        };
        out.push((b.to_string(), c.to_string()));
    }
    Ok(out)
}

impl DataSession {
    /// The crosswalk for the region's states whose county codes changed
    /// after 2020, read from each state's LODES block crosswalk. A region
    /// with no such state gets an empty crosswalk and nothing is fetched.
    ///
    /// A notice tells the planner that the state's sources use two sets of
    /// codes and how they were joined.
    pub fn code_crosswalk(&mut self, region: &Region) -> Result<CodeCrosswalk> {
        let mut xw = CodeCrosswalk::none();
        for st in region.states() {
            let Some(change) = county_change(st.code()) else {
                continue;
            };
            let (file, release, vintage) = self.lodes_crosswalk_file(&st)?;
            let f = File::open(&file.path).map_err(|e| DataError::io(&file.path, &e))?;
            let rdr = csv::ReaderBuilder::new()
                .has_headers(true)
                .from_reader(GzDecoder::new(BufReader::new(f)));
            let pairs = read_block_counties(rdr, &file.path)?;
            let before = xw.block_count();
            xw.add_state(st.code(), pairs)
                .map_err(|e| DataError::parse(file.path.display().to_string(), e.to_string()))?;
            let n = xw.block_count() - before;
            if n == 0 {
                return Err(DataError::parse(
                    file.path.display().to_string(),
                    format!("the block crosswalk lists no block in {}", st.name()),
                ));
            }
            for c in region.counties_in(&st) {
                let code = c.geoid();
                if !xw.counties_2020(&code).is_empty() {
                    continue;
                }
                return Err(DataError::Invalid(if xw.is_2020_county(&code) {
                    format!(
                        "County {code} is one of {}'s former county codes. {} in {}. Name the region by the \
                         current codes.",
                        st.name(),
                        change.what,
                        change.since
                    )
                } else {
                    format!(
                        "County {code} has no 2020 block in the LODES block crosswalk for {}, so files coded \
                         with 2020 counties cannot be matched to it.",
                        st.name()
                    )
                }));
            }
            self.add_notice(
                &format!("county-codes-{}", st.usps_lower()),
                Severity::Info,
                crosswalk_notice(&st, change, n, &release, &vintage),
            );
        }
        Ok(xw)
    }
}

/// What the planner is told about a state with two sets of county codes.
pub fn crosswalk_notice(
    st: &StateFips,
    change: &CountyChange,
    blocks: usize,
    release: &str,
    vintage: &str,
) -> String {
    let name = st.name();
    let s = st.usps_lower();
    format!(
        "{name}'s sources use two sets of county codes. {} in {}. The app reads the county list, the \
         block-group and tract boundaries, the ACS tables, and the school lists by the current codes. It reads \
         five sources by the former codes: the 2020 Census block counts of population and housing, the 2020 \
         redistricting file (group quarters), the 2020 tract to PUMA file, LODES jobs and commute flows, and \
         FHWA's HPMS road sections. It joins the two with the LODES {release} block crosswalk \
         ({s}_xwalk.csv.gz, U.S. Census Bureau, LEHD, data vintage {vintage}), which gives the current county \
         of each of {name}'s {blocks} blocks of the 2020 Census. A block keeps its 2020 tract, block group, \
         and block numbers and takes the current county's code, and block groups and tracts are summed from \
         blocks. HPMS sections are read by former county and kept where at least half their length lies \
         inside the region.",
        change.what, change.since
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A small crosswalk shaped like Connecticut's: former county 09015
    /// splits between planning regions 09150 and 09180, 09150 also takes a
    /// tract of 09013, and the water tracts of 09007 and 09011 share a
    /// code in 09130.
    pub(crate) fn sample() -> CodeCrosswalk {
        let mut xw = CodeCrosswalk::none();
        xw.add_state(
            "09",
            [
                ("090159001001000", "09150"),
                ("090159001001001", "09150"),
                ("090159001002000", "09150"),
                ("090139002001000", "09150"),
                ("090159003001000", "09180"),
                ("090079901000005", "09130"),
                ("090079901000006", "09130"),
                ("090119901000005", "09130"),
                ("090119901000007", "09180"),
            ]
            .map(|(b, c)| (b.to_string(), c.to_string())),
        )
        .unwrap();
        xw
    }

    #[test]
    fn a_block_takes_its_current_county_and_keeps_its_numbers() {
        let xw = sample();
        assert_eq!(xw.block_count(), 9);
        assert_eq!(xw.block("090159001001001").unwrap(), "091509001001001");
        assert_eq!(xw.block("090139002001000").unwrap(), "091509002001000");
        // The same former county, another planning region.
        assert_eq!(xw.block("090159003001000").unwrap(), "091809003001000");
        // A converted code is owned; a code of another state is borrowed
        // and unchanged, listed or not.
        assert!(matches!(
            xw.block("090159001001001").unwrap(),
            Cow::Owned(_)
        ));
        assert!(matches!(
            xw.block("500070001001000").unwrap(),
            Cow::Borrowed("500070001001000")
        ));
        assert!(xw.covers("09150") && !xw.covers("50007") && !xw.covers("0"));
        // A block of the state that the crosswalk does not list cannot be
        // placed, and says so.
        let e = xw.block("090159001001999").unwrap_err().to_string();
        assert!(e.contains("is not in the block crosswalk"), "{e}");
        // Text that is not a block code is an error, not a panic.
        assert!(xw.block("09\u{e9}").is_err());
    }

    #[test]
    fn an_empty_crosswalk_returns_every_code_as_given() {
        let xw = CodeCrosswalk::none();
        assert!(xw.is_empty());
        for code in ["090159001001001", "500070001001000", "", "x"] {
            assert!(matches!(xw.block(code).unwrap(), Cow::Borrowed(c) if c == code));
        }
        assert!(xw.counties_2020("09150").is_empty());
        assert!(xw.shared_codes().is_empty());
    }

    #[test]
    fn former_counties_and_tracts_of_a_current_county() {
        let xw = sample();
        let c: Vec<String> = xw.counties_2020("09150").into_iter().collect();
        assert_eq!(c, ["09013", "09015"]);
        let c: Vec<String> = xw.counties_2020("09180").into_iter().collect();
        assert_eq!(c, ["09011", "09015"]);
        assert!(xw.counties_2020("09190").is_empty());
        // Former county codes are known as such; current ones and parts of
        // codes are not.
        assert!(xw.is_2020_county("09015") && xw.is_2020_county("09007"));
        assert!(!xw.is_2020_county("09150") && !xw.is_2020_county("0901"));
        assert!(!xw.is_2020_county("09001") && !xw.is_2020_county("50007"));
        assert_eq!(
            xw.tracts_2020("09150")
                .iter()
                .map(|(t, _)| t.as_str())
                .collect::<Vec<_>>(),
            ["09150900100", "09150900200"]
        );
        // The water tract of 09130 has blocks of two 2020 tracts: most
        // blocks first.
        assert_eq!(
            xw.tracts_2020("09130"),
            vec![(
                "09130990100".to_string(),
                vec![
                    ("09007990100".to_string(), 2),
                    ("09011990100".to_string(), 1)
                ]
            )]
        );
    }

    #[test]
    fn two_blocks_with_one_current_code_are_listed() {
        let xw = sample();
        let shared: Vec<(&String, &Vec<String>)> = xw.shared_codes().iter().collect();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].0, "091309901000005");
        assert_eq!(
            shared[0].1,
            &vec!["090079901000005".to_string(), "090119901000005".to_string()]
        );
        // The planner is told when such a code is in the region, and only then.
        use crate::region::CountyFips;
        let region = |c: &str| Region::new("t", [CountyFips::new("09", c).unwrap()]).unwrap();
        assert_eq!(
            xw.shared_codes_notice(&region("130")).unwrap(),
            "Block codes in the region that stand for more than one 2020 block, because former counties \
             numbered a tract and its blocks alike: 091309901000005 (2020 blocks 090079901000005 and \
             090119901000005). The 2020 population, housing, area, and jobs of those blocks are added together \
             under the one code."
        );
        assert_eq!(xw.shared_codes_notice(&region("150")), None);
    }

    #[test]
    fn bad_rows_are_refused() {
        let pair = |b: &str, c: &str| [(b.to_string(), c.to_string())];
        let mut xw = CodeCrosswalk::none();
        // Not 15 digits, not in the state, a county of another state.
        assert!(xw.add_state("09", pair("09015900100100", "09150")).is_err());
        assert!(
            xw.add_state("09", pair("500070001001000", "09150"))
                .is_err()
        );
        assert!(
            xw.add_state("09", pair("090159001001000", "50007"))
                .is_err()
        );
        assert!(xw.add_state("09", pair("090159001001000", "0915")).is_err());
        // One block in two current counties.
        xw.add_state("09", pair("090159001001000", "09150"))
            .unwrap();
        let e = xw
            .add_state("09", pair("090159001001000", "09180"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("two current counties"), "{e}");
        // The same row twice is harmless and counted once.
        xw.add_state("09", pair("090159001001000", "09150"))
            .unwrap();
        assert_eq!(xw.block_count(), 1);
        assert_eq!(
            xw.tracts_2020("09150")[0].1,
            [("09015900100".to_string(), 1)]
        );
    }

    #[test]
    fn reads_the_two_columns_by_name() {
        let text = "tabblk2020,st,cty,ctyname,bgrp\n\
                    090159001001000,09,09150,Northeastern Connecticut Planning Region,091509001001\n\
                    090159003001000,09,09180,Southeastern Connecticut Planning Region,091809003001\n";
        let rdr = csv::ReaderBuilder::new().from_reader(text.as_bytes());
        let pairs = read_block_counties(rdr, Path::new("ct_xwalk.csv")).unwrap();
        assert_eq!(
            pairs,
            [
                ("090159001001000".to_string(), "09150".to_string()),
                ("090159003001000".to_string(), "09180".to_string())
            ]
        );
        let no_cty = "tabblk2020,st\n090159001001000,09\n";
        let rdr = csv::ReaderBuilder::new().from_reader(no_cty.as_bytes());
        let e = read_block_counties(rdr, Path::new("ct_xwalk.csv"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no cty column"), "{e}");
    }

    /// The session reads the state's LODES block crosswalk, checks it
    /// against the publisher's checksum, and tells the planner once. A
    /// region in a state with no county change asks for nothing.
    #[test]
    fn a_region_in_a_changed_state_reads_the_lodes_crosswalk_and_gets_a_notice() {
        use crate::cache::NetworkMode;
        use crate::fetch::tests::{Script, ok};
        use crate::region::CountyFips;
        use crate::session::tests::{session, temp_dir};
        use std::io::Write;

        let root = temp_dir("county-change");
        let csv = b"tabblk2020,st,cty\n090159001001000,09,09150\n090139002001000,09,09150\n\
                    090159003001000,09,09180\n";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(csv).unwrap();
        let gz = gz.finish().unwrap();
        let sum = format!("{}  ct_xwalk.csv\n", crate::sha256::sha256_hex(csv));
        let version =
            b"CT (Connecticut)\nData Vintage: 20261014_0725\nRelease Format Version 8.5\n";
        let script = Script::new(vec![
            ok(200, vec![], version),
            ok(200, vec![], &gz),
            ok(200, vec![], sum.as_bytes()),
        ]);
        let ct = |county: &str| Region::new("t", [CountyFips::new("09", county).unwrap()]).unwrap();
        let mut s = session(&script, &root, NetworkMode::Online);
        let xw = s.code_crosswalk(&ct("150")).unwrap();
        assert_eq!(xw.block_count(), 3);
        assert_eq!(xw.block("090139002001000").unwrap(), "091509002001000");
        let urls: Vec<String> = script.requests().into_iter().map(|r| r.url).collect();
        assert_eq!(
            urls,
            [
                "https://lehd.ces.census.gov/data/lodes/LODES8/ct/version.txt",
                "https://lehd.ces.census.gov/data/lodes/LODES8/ct/ct_xwalk.csv.gz",
                "https://lehd.ces.census.gov/data/lodes/LODES8/ct/ct_xwalk.csv.sha256sum",
            ]
        );
        // Asked for again, the cached file is used and the notice is not
        // repeated.
        assert_eq!(s.code_crosswalk(&ct("150")).unwrap(), xw);
        assert_eq!(script.requests().len(), 3);
        let notices = &s.ledger().notices;
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].dataset_id, "county-codes-ct");
        assert_eq!(notices[0].severity, Severity::Info);
        assert_eq!(
            notices[0].message,
            crosswalk_notice(
                &StateFips::new("09").unwrap(),
                county_change("09").unwrap(),
                3,
                "8.5",
                "20261014_0725"
            )
        );
        // The crosswalk file is in the ledger with its publisher checksum.
        let rec = &s.ledger().records[0];
        assert_eq!(rec.dataset_id, "lodes8-xwalk-ct");
        assert!(rec.publisher_checksum.as_ref().unwrap().verified);

        // A county code the crosswalk does not list cannot be matched to
        // the files coded with 2020 counties, and the read stops.
        let e = s.code_crosswalk(&ct("190")).unwrap_err().to_string();
        assert!(
            e.contains(
                "County 09190 has no 2020 block in the LODES block crosswalk for Connecticut"
            ),
            "{e}"
        );
        // A former county code is named as one.
        let e = s.code_crosswalk(&ct("015")).unwrap_err().to_string();
        assert_eq!(
            e,
            "County 09015 is one of Connecticut's former county codes. The Census Bureau replaced \
             Connecticut's eight counties (codes 09001 to 09015) with nine planning regions (codes 09110 to \
             09190) in 2022. Name the region by the current codes."
        );

        // Vermont: nothing is fetched, nothing is converted, nothing is said.
        let none = Script::new(vec![]);
        let mut s = session(&none, &root.join("vt"), NetworkMode::Online);
        let vt = Region::new("t", [CountyFips::new("50", "007").unwrap()]).unwrap();
        assert!(s.code_crosswalk(&vt).unwrap().is_empty());
        assert!(none.requests().is_empty());
        assert!(s.ledger().notices.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn what_the_cache_lacks_is_listed_for_the_reader_and_the_crosswalk_together() {
        use crate::error::MissingItem;
        let item = |what: &str| MissingItem {
            what: what.to_string(),
            url: format!("https://h.test/{what}"),
            cache_path: what.to_string(),
            reason: None,
        };
        let missing = |names: &[&str]| DataError::MissingFromCache {
            items: names.iter().map(|n| item(n)).collect(),
        };
        let listed = |r: Result<(u8, CodeCrosswalk)>| match r {
            Err(DataError::MissingFromCache { items }) => {
                items.into_iter().map(|i| i.what).collect::<Vec<_>>()
            }
            other => panic!("expected missing files, got {other:?}"),
        };
        // Both lack files: one list, the reader's first, nothing twice.
        assert_eq!(
            listed(with_crosswalk(
                Err(missing(&["blocks", "version"])),
                Err(missing(&["version", "crosswalk"]))
            )),
            ["blocks", "version", "crosswalk"]
        );
        // Only one lacks files: its list.
        assert_eq!(
            listed(with_crosswalk(Ok(1), Err(missing(&["crosswalk"])))),
            ["crosswalk"]
        );
        assert_eq!(
            listed(with_crosswalk(
                Err(missing(&["blocks"])),
                Ok(CodeCrosswalk::none())
            )),
            ["blocks"]
        );
        // Neither: the files and the crosswalk.
        let (files, xw) = with_crosswalk(Ok(7), Ok(sample())).unwrap();
        assert_eq!((files, xw.block_count()), (7, 9));
        // Any other error comes before a list of missing files, the
        // reader's own first.
        let bad = |m: &str| DataError::Invalid(m.to_string());
        let e = with_crosswalk::<u8>(Err(bad("reader")), Err(missing(&["crosswalk"])));
        assert_eq!(e.unwrap_err().to_string(), "reader");
        let e = with_crosswalk::<u8>(Err(missing(&["blocks"])), Err(bad("crosswalk")));
        assert_eq!(e.unwrap_err().to_string(), "crosswalk");
        let e = with_crosswalk::<u8>(Err(bad("reader")), Err(bad("crosswalk")));
        assert_eq!(e.unwrap_err().to_string(), "reader");
        let e = with_crosswalk::<u8>(Ok(1), Err(bad("crosswalk")));
        assert_eq!(e.unwrap_err().to_string(), "crosswalk");
    }

    #[test]
    fn a_release_older_than_the_change_is_refused_for_the_changed_state_only() {
        use crate::region::CountyFips;
        let region = |s: &str, c: &str| Region::new("t", [CountyFips::new(s, c).unwrap()]).unwrap();
        let ct = region("09", "150");
        let e = check_release_uses_current_counties(
            &ct,
            "The ACS 5-year release that ends in 2021",
            2021,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            e,
            "The ACS 5-year release that ends in 2021 lists Connecticut by its former county codes, and the \
             region is named by the current ones. The Census Bureau replaced Connecticut's eight counties \
             (codes 09001 to 09015) with nine planning regions (codes 09110 to 09190) in 2022. Use a release \
             from 2022 or later."
        );
        assert!(check_release_uses_current_counties(&ct, "x", 2022).is_ok());
        assert!(check_release_uses_current_counties(&ct, "x", 2024).is_ok());
        // Vermont has no change: any year passes.
        assert!(check_release_uses_current_counties(&region("50", "007"), "x", 2015).is_ok());
    }

    #[test]
    fn only_listed_states_have_a_change() {
        assert_eq!(county_change("09").unwrap().since, 2022);
        assert!(county_change("50").is_none());
        // Every listed state is a real state code.
        for c in COUNTY_CHANGES {
            assert!(StateFips::new(c.state).is_ok(), "{}", c.state);
        }
    }

    #[test]
    fn the_notice_names_both_code_sets_the_rule_and_the_source() {
        let st = StateFips::new("09").unwrap();
        let n = crosswalk_notice(
            &st,
            county_change("09").unwrap(),
            49_926,
            "8.5",
            "20261014_0725",
        );
        for want in [
            "Connecticut's sources use two sets of county codes.",
            "09001 to 09015",
            "09110 to 09190",
            "in 2022.",
            "LODES 8.5 block crosswalk (ct_xwalk.csv.gz, U.S. Census Bureau, LEHD, data vintage 20261014_0725)",
            "49926 blocks of the 2020 Census",
            "takes the current county's code",
            "the 2020 tract to PUMA file",
            "LODES jobs and commute flows",
            "FHWA's HPMS road sections",
        ] {
            assert!(n.contains(want), "missing {want:?} in: {n}");
        }
        assert!(!n.contains('\u{2014}'));
    }
}

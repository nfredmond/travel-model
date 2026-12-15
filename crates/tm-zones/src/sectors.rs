//! MTC's six employment categories and the LODES columns that feed them.
//!
//! MTC's crosswalk from two-digit NAICS sectors to its six categories is
//! `NAICS2_EMPSIX` in `utilities/taz-data-baseyears/common.py` (lines 19 to
//! 40) of the BayAreaMetro `travel-model-one` repository (master, commit
//! 69217ac, read 2026-11-15), "from petrale ... NAICS_to_EMPSIX.xlsx, abag-6
//! worksheet". MTC applies the same crosswalk to LODES `CNS` columns in
//! `lodes_wac_to_TAZ.py` (lines 66 to 87). The `CNS` column to NAICS sector
//! pairs are from the LODES Technical Documentation, version 8.5, revision
//! 20261019 (WAC file structure).

/// One MTC employment category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sector {
    /// Land-use column, for example `RETEMPN`.
    pub column: &'static str,
    /// MTC's name for the category.
    pub name: &'static str,
    /// Two-digit NAICS sectors in the category.
    pub naics: &'static [&'static str],
    /// LODES WAC columns summed into it.
    pub lodes: &'static [&'static str],
}

/// The six categories, in the order the land-use table lists them.
pub const MTC_SECTORS: [Sector; 6] = [
    Sector {
        column: "RETEMPN",
        name: "retail trade",
        naics: &["44-45"],
        lodes: &["CNS07"],
    },
    Sector {
        column: "FPSEMPN",
        name: "financial and professional services",
        naics: &["52", "53", "54", "55", "56"],
        lodes: &["CNS10", "CNS11", "CNS12", "CNS13", "CNS14"],
    },
    Sector {
        column: "HEREMPN",
        name: "health, educational, and recreational services",
        naics: &["61", "62", "71", "72", "81"],
        lodes: &["CNS15", "CNS16", "CNS17", "CNS18", "CNS19"],
    },
    Sector {
        column: "OTHEMPN",
        name: "other (construction, information, government)",
        naics: &["23", "51", "92"],
        lodes: &["CNS04", "CNS09", "CNS20"],
    },
    Sector {
        column: "AGREMPN",
        name: "agriculture and natural resources",
        naics: &["11", "21"],
        lodes: &["CNS01", "CNS02"],
    },
    Sector {
        column: "MWTEMPN",
        name: "manufacturing, wholesale, transportation, and utilities",
        naics: &["22", "31-33", "42", "48-49"],
        lodes: &["CNS03", "CNS05", "CNS06", "CNS08"],
    },
];

/// Citation for the crosswalk.
pub const SECTOR_SOURCE: &str = "MTC Travel Model One, NAICS2_EMPSIX crosswalk in utilities/taz-data-baseyears/common.py \
     lines 19-40 (github.com/BayAreaMetro/travel-model-one, commit 69217ac, read 2026-11-15); LODES Technical \
     Documentation 8.5, rev. 20261019, for the CNS01-CNS20 NAICS sectors";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_lodes_sector_lands_in_exactly_one_category() {
        let mut seen = BTreeSet::new();
        for s in &MTC_SECTORS {
            assert_eq!(s.naics.len(), s.lodes.len(), "{}", s.column);
            for c in s.lodes {
                assert!(seen.insert(*c), "{c} is in two categories");
            }
        }
        let all: BTreeSet<String> = (1..=20).map(|i| format!("CNS{i:02}")).collect();
        let seen: BTreeSet<String> = seen.into_iter().map(str::to_string).collect();
        assert_eq!(seen, all);
    }

    /// The whole crosswalk against MTC's own tables, typed from the source:
    /// `CNS_NAICS` in `lodes_wac_to_TAZ.py` (lines 66 to 87) gives each LODES
    /// column its NAICS sector, and `NAICS2_EMPSIX` in `common.py` (lines 19
    /// to 40) gives each sector its category (travel-model-one commit
    /// 69217ac, read 2026-11-15). A column moved to another category, or
    /// paired with another sector, fails here.
    #[test]
    fn crosswalk_is_mtcs_table_row_by_row() {
        let mtc = [
            ("CNS01", "11", "AGREMPN"),
            ("CNS02", "21", "AGREMPN"),
            ("CNS03", "22", "MWTEMPN"),
            ("CNS04", "23", "OTHEMPN"),
            ("CNS05", "31-33", "MWTEMPN"),
            ("CNS06", "42", "MWTEMPN"),
            ("CNS07", "44-45", "RETEMPN"),
            ("CNS08", "48-49", "MWTEMPN"),
            ("CNS09", "51", "OTHEMPN"),
            ("CNS10", "52", "FPSEMPN"),
            ("CNS11", "53", "FPSEMPN"),
            ("CNS12", "54", "FPSEMPN"),
            ("CNS13", "55", "FPSEMPN"),
            ("CNS14", "56", "FPSEMPN"),
            ("CNS15", "61", "HEREMPN"),
            ("CNS16", "62", "HEREMPN"),
            ("CNS17", "71", "HEREMPN"),
            ("CNS18", "72", "HEREMPN"),
            ("CNS19", "81", "HEREMPN"),
            ("CNS20", "92", "OTHEMPN"),
        ];
        for (cns, naics, column) in mtc {
            let s = MTC_SECTORS
                .iter()
                .find(|s| s.column == column)
                .unwrap_or_else(|| panic!("no category {column}"));
            let i = s
                .lodes
                .iter()
                .position(|c| *c == cns)
                .unwrap_or_else(|| panic!("{cns} is not in {column}"));
            assert_eq!(s.naics[i], naics, "{cns}");
        }
        // The land-use table lists the categories in this order.
        assert_eq!(
            MTC_SECTORS.map(|s| s.column),
            [
                "RETEMPN", "FPSEMPN", "HEREMPN", "OTHEMPN", "AGREMPN", "MWTEMPN"
            ]
        );
    }
}

//! ACS Public Use Microdata Sample (PUMS), 5-year, household and person
//! records for the region's states. Every column is available by name; the
//! serial number, PUMA code, and main weight are typed.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta};
use crate::region::{Region, StateFips};
use crate::session::{DataSession, FileSpec};
use crate::vintage::{Vintage, VintageChoice, YearChoice};

const PUMS_ROOT: &str = "https://www2.census.gov/programs-surveys/acs/data/pums/";

/// Household or person records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PumsKind {
    Household,
    Person,
}

impl PumsKind {
    fn letter(self) -> char {
        match self {
            PumsKind::Household => 'h',
            PumsKind::Person => 'p',
        }
    }
    /// Name of the main weight column.
    pub fn weight_column(self) -> &'static str {
        match self {
            PumsKind::Household => "WGTP",
            PumsKind::Person => "PWGTP",
        }
    }
}

/// PUMS records from one file.
#[derive(Clone, Debug)]
pub struct PumsTable {
    pub kind: PumsKind,
    pub state: StateFips,
    pub vintage: Vintage,
    /// Column names in file order.
    pub columns: Vec<String>,
    /// Name of the PUMA column used (`PUMA`, or `PUMA20`/`PUMA10` in files
    /// that span two PUMA vintages).
    pub puma_column: String,
    records: Vec<csv::StringRecord>,
    weights: Vec<i64>,
    i_serial: usize,
    i_puma: usize,
}

impl PumsTable {
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    /// A cell as published (empty string for a blank cell).
    pub fn get(&self, row: usize, column: &str) -> Option<&str> {
        let i = self.column_index(column)?;
        self.records.get(row)?.get(i)
    }

    /// A cell by column index.
    pub fn get_at(&self, row: usize, column: usize) -> Option<&str> {
        self.records.get(row)?.get(column)
    }

    pub fn serial_no(&self, row: usize) -> &str {
        &self.records[row][self.i_serial]
    }

    /// Five-digit PUMA code.
    pub fn puma(&self, row: usize) -> &str {
        &self.records[row][self.i_puma]
    }

    /// The main weight (`WGTP` or `PWGTP`).
    pub fn weight(&self, row: usize) -> i64 {
        self.weights[row]
    }

    /// Replicate weight `k` (1 to 80), parsed on demand.
    pub fn replicate_weight(&self, row: usize, k: u8) -> Option<i64> {
        let name = format!("{}{k}", self.kind.weight_column());
        self.get(row, &name)?.trim().parse().ok()
    }

    /// Sum of the main weight over all records.
    pub fn weight_sum(&self) -> i64 {
        self.weights.iter().sum()
    }

    /// Sum of the main weight over records that pass a filter.
    pub fn weight_sum_where(&self, keep: impl Fn(usize) -> bool) -> i64 {
        (0..self.len())
            .filter(|&r| keep(r))
            .map(|r| self.weights[r])
            .sum()
    }
}

/// Reads a PUMS CSV.
pub fn read_pums_csv<R: Read>(
    reader: R,
    file: &str,
    kind: PumsKind,
    state: StateFips,
    vintage: Vintage,
) -> Result<PumsTable> {
    read_pums_csv_columns(reader, file, kind, state, vintage, None)
}

/// Reads a PUMS CSV, keeping only the named columns (plus `SERIALNO`, the
/// PUMA column, and the main weight) when `keep` is given. A state's person
/// file has about 290 columns; keeping the dozen a model needs cuts memory
/// by a factor of 20 for large states. A named column that is not in the
/// file is an error.
pub fn read_pums_csv_columns<R: Read>(
    reader: R,
    file: &str,
    kind: PumsKind,
    state: StateFips,
    vintage: Vintage,
    keep: Option<&[&str]>,
) -> Result<PumsTable> {
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(reader);
    let headers = rdr
        .headers()
        .map_err(|e| DataError::parse(file, e.to_string()))?
        .clone();
    let all: Vec<String> = headers.iter().map(str::to_string).collect();
    let find_all = |n: &str| all.iter().position(|c| c == n);
    let puma_name = ["PUMA", "PUMA20", "PUMA10"]
        .iter()
        .find(|n| find_all(n).is_some())
        .ok_or_else(|| DataError::parse(file, "no PUMA column"))?
        .to_string();
    // Positions in the file of the columns kept, in file order.
    let picked: Vec<usize> = match keep {
        None => (0..all.len()).collect(),
        Some(names) => {
            for n in names {
                if find_all(n).is_none() {
                    return Err(DataError::parse(file, format!("no {n} column")));
                }
            }
            (0..all.len())
                .filter(|&i| {
                    let c = all[i].as_str();
                    c == "SERIALNO"
                        || c == puma_name
                        || c == kind.weight_column()
                        || names.contains(&c)
                })
                .collect()
        }
    };
    let columns: Vec<String> = picked.iter().map(|&i| all[i].clone()).collect();
    let find = |n: &str| columns.iter().position(|c| c == n);
    let i_serial = find("SERIALNO").ok_or_else(|| DataError::parse(file, "no SERIALNO column"))?;
    let i_puma = find(&puma_name).expect("kept");
    let puma_column = puma_name.clone();
    let i_w = find(kind.weight_column())
        .ok_or_else(|| DataError::parse(file, format!("no {} column", kind.weight_column())))?;
    let subset = picked.len() != all.len();
    let mut records = Vec::new();
    let mut weights = Vec::new();
    let mut rec = csv::StringRecord::new();
    let mut line = 1u64;
    while rdr
        .read_record(&mut rec)
        .map_err(|e| DataError::parse(file, e.to_string()))?
    {
        line += 1;
        if rec.len() != all.len() {
            return Err(DataError::parse(
                file,
                format!(
                    "line {line} has {} fields, expected {}",
                    rec.len(),
                    all.len()
                ),
            ));
        }
        let kept = if subset {
            picked
                .iter()
                .map(|&i| &rec[i])
                .collect::<csv::StringRecord>()
        } else {
            rec.clone()
        };
        let w = kept[i_w].trim();
        let w: i64 = w.parse().map_err(|_| {
            DataError::parse(
                file,
                format!("line {line}: weight {w:?} is not a whole number"),
            )
        })?;
        weights.push(w);
        records.push(kept);
    }
    Ok(PumsTable {
        kind,
        state,
        vintage,
        columns,
        puma_column,
        records,
        weights,
        i_serial,
        i_puma,
    })
}

/// Household and person records for one state.
#[derive(Clone, Debug)]
pub struct PumsState {
    pub households: PumsTable,
    pub persons: PumsTable,
}

fn read_zip_csv(
    path: &Path,
    kind: PumsKind,
    state: StateFips,
    vintage: Vintage,
    keep: Option<&[&str]>,
) -> Result<PumsTable> {
    let name = path.display().to_string();
    let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
    let mut zip = zip::ZipArchive::new(BufReader::new(f))
        .map_err(|e| DataError::parse(&name, e.to_string()))?;
    let member = crate::archive::find_member(&zip, ".csv")
        .ok_or_else(|| DataError::parse(&name, "no .csv file inside"))?;
    let m = zip
        .by_name(&member)
        .map_err(|e| DataError::parse(&name, e.to_string()))?;
    read_pums_csv_columns(
        BufReader::with_capacity(1 << 20, m),
        &format!("{name}:{member}"),
        kind,
        state,
        vintage,
        keep,
    )
}

/// Last year of the first 5-year PUMS release that carries 2020 PUMA codes:
/// the 2018 to 2022 file. Releases that end in 2022 or 2023 hold two
/// columns, `PUMA10` and `PUMA20`, and only their 2022 and later records
/// have a 2020 code. Releases that end in 2021 or earlier have one column,
/// `PUMA`, on the 2010 definition ("Public use microdata area code based on
/// 2010 Census definition", PUMS 2017-2021 data dictionary), which the 2020
/// tract to PUMA relationship file cannot place.
pub const FIRST_PUMS_YEAR_WITH_2020_PUMAS: u16 = 2022;

impl DataSession {
    /// The evidence that the PUMS 5-year folder for `y` lists the household
    /// and person files of every state in the region, or `None` when the
    /// folder is missing or lacks one of them.
    fn pums_listing_evidence(&mut self, region: &Region, y: u16) -> Result<Option<String>> {
        let url = format!("{PUMS_ROOT}{y}/5-Year/");
        let l = match self.index_text(&url, "PUMS 5-year listing", Expect::Html) {
            Ok(l) => l,
            Err(DataError::Http { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let names = l.names();
        let all = region.states().iter().all(|st| {
            let u = st.usps_lower();
            names.contains(&format!("csv_h{u}.zip")) && names.contains(&format!("csv_p{u}.zip"))
        });
        Ok(all.then(|| format!("household and person files listed at {}", l.describe())))
    }

    /// The newest ACS 5-year PUMS release (named by its last year) that has
    /// household and person files for every state in the region. A set year
    /// is returned as given, without reading a listing.
    pub fn pums_year(&mut self, region: &Region, year: YearChoice) -> Result<VintageChoice> {
        let region = region.clone();
        self.discover_year(
            year,
            "ACS 5-year PUMS files for the region's states",
            PUMS_ROOT,
            "",
            "/",
            move |s, y| s.pums_listing_evidence(&region, y),
        )
    }

    /// True when the PUMS 5-year release ending in `y` lists household and
    /// person files for every state in the region.
    pub fn pums_has_year(&mut self, region: &Region, y: u16) -> Result<bool> {
        Ok(self.pums_listing_evidence(region, y)?.is_some())
    }

    /// PUMS 5-year household and person records for each state in the region.
    pub fn pums(&mut self, region: &Region, year: YearChoice) -> Result<Vec<PumsState>> {
        self.pums_columns(region, year, None, None)
    }

    /// Like [`DataSession::pums`], keeping only the named household and
    /// person columns (plus the serial number, PUMA, and main weight). `None`
    /// keeps every column.
    pub fn pums_columns(
        &mut self,
        region: &Region,
        year: YearChoice,
        household_columns: Option<&[&str]>,
        person_columns: Option<&[&str]>,
    ) -> Result<Vec<PumsState>> {
        let states = region.states();
        let choice = self.pums_year(region, year)?;
        let y = choice.year;
        let v = Vintage::span(y - 4, y);
        let mut out = Vec::new();
        for st in states {
            let u = st.usps_lower();
            let specs: Vec<FileSpec> = [PumsKind::Household, PumsKind::Person]
                .iter()
                .map(|&k| {
                    let file_name = format!("csv_{}{u}.zip", k.letter());
                    let what = if k == PumsKind::Household { "housing unit" } else { "person" };
                    FileSpec {
                        dataset_id: format!("acs5-pums-{}-{u}", k.letter()),
                        url: format!("{PUMS_ROOT}{y}/5-Year/{file_name}"),
                        file_name,
                        with_key: false,
                        expect: Expect::Data,
                        label: format!("ACS {} PUMS {what} records, {}", v.describe(), st.name()),
                        meta: DatasetMeta {
                            title: format!("ACS {} 5-year PUMS {what} records, {}", v.describe(), st.name()),
                            publisher: CENSUS_PUBLISHER.into(),
                            license: CENSUS_TERMS.into(),
                            attribution: format!(
                                "Source: U.S. Census Bureau, {} American Community Survey 5-Year Public Use Microdata Sample.",
                                v.describe()
                            ),
                            vintage: v.label(),
                            vintage_method: choice.method.clone(),
                        },
                        checksum: None,
                    }
                })
                .collect();
            let files = self.ensure_files(&specs)?;
            out.push(PumsState {
                households: read_zip_csv(
                    &files[0].path,
                    PumsKind::Household,
                    st.clone(),
                    v,
                    household_columns,
                )?,
                persons: read_zip_csv(
                    &files[1].path,
                    PumsKind::Person,
                    st.clone(),
                    v,
                    person_columns,
                )?,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "RT,SERIALNO,DIVISION,PUMA,REGION,STATE,ADJINC,WGTP,NP,TYPEHUGQ,VEH,WGTP1,WGTP2\n\
        H,2020GQ0000647,1,00400,1,50,1222017,0,1,2,,0,0\n\
        H,2020HU0000001,1,00100,1,50,1222017,42,3,1,2,40,44\n\
        H,2020HU0000002,1,00200,1,50,1222017,17,0,1,,15,19\n";

    fn vt() -> StateFips {
        StateFips::new("50").unwrap()
    }

    #[test]
    fn reads_household_records() {
        let t = read_pums_csv(
            H.as_bytes(),
            "h.csv",
            PumsKind::Household,
            vt(),
            Vintage::span(2020, 2024),
        )
        .unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!(t.puma_column, "PUMA");
        assert_eq!(t.puma(1), "00100");
        assert_eq!(t.serial_no(1), "2020HU0000001");
        assert_eq!(t.weight(1), 42);
        assert_eq!(t.weight_sum(), 59);
        // Occupied housing units: TYPEHUGQ 1 and NP above 0.
        let occ = t
            .weight_sum_where(|r| t.get(r, "TYPEHUGQ") == Some("1") && t.get(r, "NP") != Some("0"));
        assert_eq!(occ, 42);
        assert_eq!(t.get(0, "VEH"), Some(""));
        assert_eq!(t.get(1, "VEH"), Some("2"));
        assert_eq!(t.replicate_weight(1, 2), Some(44));
        assert_eq!(t.replicate_weight(1, 80), None);
        assert_eq!(t.get(1, "NOPE"), None);
    }

    #[test]
    fn keeps_only_named_columns() {
        let t = read_pums_csv_columns(
            H.as_bytes(),
            "h.csv",
            PumsKind::Household,
            vt(),
            Vintage::span(2020, 2024),
            Some(&["NP", "VEH"]),
        )
        .unwrap();
        assert_eq!(t.columns, ["SERIALNO", "PUMA", "WGTP", "NP", "VEH"]);
        assert_eq!(t.get(1, "VEH"), Some("2"));
        assert_eq!(t.get(1, "TYPEHUGQ"), None);
        assert_eq!(t.serial_no(1), "2020HU0000001");
        assert_eq!(t.puma(1), "00100");
        assert_eq!(t.weight(1), 42);
        let e = read_pums_csv_columns(
            H.as_bytes(),
            "h.csv",
            PumsKind::Household,
            vt(),
            Vintage::span(2020, 2024),
            Some(&["NOPE"]),
        )
        .unwrap_err();
        assert!(e.to_string().contains("no NOPE column"), "{e}");
    }

    #[test]
    fn reads_older_puma_names_and_rejects_bad_weights() {
        let p =
            "RT,SERIALNO,SPORDER,PUMA10,PUMA20,ST,PWGTP,AGEP\nP,2019HU1,1,00100,-0009,50,12,40\n";
        let t = read_pums_csv(
            p.as_bytes(),
            "p.csv",
            PumsKind::Person,
            vt(),
            Vintage::span(2018, 2022),
        )
        .unwrap();
        assert_eq!(t.puma_column, "PUMA20");
        assert_eq!(t.weight(0), 12);
        let bad = "RT,SERIALNO,PUMA,ST,PWGTP\nP,1,00100,50,1.5\n";
        assert!(
            read_pums_csv(
                bad.as_bytes(),
                "p.csv",
                PumsKind::Person,
                vt(),
                Vintage::year(2024)
            )
            .is_err()
        );
        let short = "RT,SERIALNO,PUMA,ST,PWGTP\nP,1,00100,50\n";
        assert!(
            read_pums_csv(
                short.as_bytes(),
                "p.csv",
                PumsKind::Person,
                vt(),
                Vintage::year(2024)
            )
            .is_err()
        );
    }
}

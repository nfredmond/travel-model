//! LEHD Origin-Destination Employment Statistics (LODES 8): workplace area
//! characteristics (WAC), residence area characteristics (RAC), the
//! origin-destination main and aux files, and the block crosswalk, by state.
//!
//! Every download is checked against the publisher's `.sha256sum` file, which
//! covers the decompressed CSV. Block rows are summed to block groups with
//! exact integer arithmetic.
//!
//! LODES block codes are 2020 Census codes. In a state whose county codes
//! changed after 2020 (Connecticut), every block code is converted to the
//! current county as it is read, in whichever state's file it appears, so a
//! region named by current counties finds its jobs and flows. See
//! [`crate::county_change`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};

use crate::county_change::{CodeCrosswalk, with_crosswalk};
use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{CENSUS_PUBLISHER, CENSUS_TERMS, DatasetMeta, Severity};
use crate::region::{Region, StateFips};
use crate::session::{CachedFile, ChecksumSpec, DataSession, FileSpec};
use crate::vintage::{YearChoice, years_matching};

const LODES_ROOT: &str = "https://lehd.ces.census.gov/data/lodes/LODES8/";

/// LODES job types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum JobType {
    /// All jobs.
    #[default]
    JT00,
    /// Primary jobs.
    JT01,
    /// All private jobs.
    JT02,
    /// Private primary jobs.
    JT03,
    /// All federal jobs.
    JT04,
    /// Federal primary jobs.
    JT05,
}

impl JobType {
    pub fn code(self) -> &'static str {
        match self {
            JobType::JT00 => "JT00",
            JobType::JT01 => "JT01",
            JobType::JT02 => "JT02",
            JobType::JT03 => "JT03",
            JobType::JT04 => "JT04",
            JobType::JT05 => "JT05",
        }
    }
    pub fn describe(self) -> &'static str {
        match self {
            JobType::JT00 => "all jobs",
            JobType::JT01 => "primary jobs",
            JobType::JT02 => "all private jobs",
            JobType::JT03 => "private primary jobs",
            JobType::JT04 => "all federal jobs",
            JobType::JT05 => "federal primary jobs",
        }
    }
}

/// Options for a LODES request.
#[derive(Clone, Copy, Debug, Default)]
pub struct LodesOptions {
    pub year: YearChoice,
    pub job_type: JobType,
}

impl LodesOptions {
    /// Count all jobs at workplaces for employment by sector, zone weights
    /// and truck generation. Census LODES 8.5, file names, pp. 4-5.
    pub const fn employment() -> Self {
        Self {
            year: YearChoice::Latest,
            job_type: JobType::JT00,
        }
    }

    /// The resident model assigns one usual workplace per worker. Use the
    /// primary job for OD flows and both comparison totals (RAC and WAC).
    pub const fn commuting() -> Self {
        Self {
            year: YearChoice::Latest,
            job_type: JobType::JT01,
        }
    }
}

/// Block or block-group rows with integer job counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LodesTable {
    /// `w_geocode` (workplace) or `h_geocode` (residence).
    pub geocode_column: String,
    /// Count columns in file order, for example `C000`, `CA01`, ..., `CFS05`.
    pub columns: Vec<String>,
    /// Sorted by geocode.
    pub rows: Vec<LodesRow>,
    /// Distinct `createdate` values seen.
    pub create_dates: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LodesRow {
    /// 15-digit 2020 census block, or 12-digit block group after aggregation.
    /// In a state whose county codes changed after 2020 the first five
    /// digits are the current county (see [`crate::county_change`]).
    pub geocode: String,
    pub values: Vec<i64>,
}

impl LodesTable {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    /// Sum of one column over all rows.
    pub fn total(&self, name: &str) -> Option<i64> {
        let i = self.column(name)?;
        Some(self.rows.iter().map(|r| r.values[i]).sum())
    }

    /// Sums block rows to block groups (first 12 digits) exactly.
    pub fn to_block_groups(&self) -> LodesTable {
        let mut acc: BTreeMap<&str, Vec<i64>> = BTreeMap::new();
        for r in &self.rows {
            let bg = &r.geocode[..r.geocode.len().min(12)];
            let e = acc.entry(bg).or_insert_with(|| vec![0; self.columns.len()]);
            for (a, v) in e.iter_mut().zip(&r.values) {
                *a = a.checked_add(*v).expect("job counts fit in i64");
            }
        }
        LodesTable {
            geocode_column: self.geocode_column.clone(),
            columns: self.columns.clone(),
            rows: acc
                .into_iter()
                .map(|(g, values)| LodesRow {
                    geocode: g.to_string(),
                    values,
                })
                .collect(),
            create_dates: self.create_dates.clone(),
        }
    }
}

/// Whether an OD flow comes from the main file (home and work in the state)
/// or the aux file (work in the state, home in another state).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum OdPart {
    Main,
    Aux,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OdFlow {
    pub w_geocode: String,
    pub h_geocode: String,
    pub part: OdPart,
    pub values: Vec<i64>,
}

/// Origin-destination flows, block to block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OdTable {
    /// `S000`, `SA01`, ..., `SI03`.
    pub columns: Vec<String>,
    /// Sorted by (part, workplace, home).
    pub flows: Vec<OdFlow>,
}

impl OdTable {
    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    /// Sum of a column over flows that pass a filter.
    pub fn total_where(&self, name: &str, keep: impl Fn(&OdFlow) -> bool) -> Option<i64> {
        let i = self.column(name)?;
        Some(
            self.flows
                .iter()
                .filter(|f| keep(f))
                .map(|f| f.values[i])
                .sum(),
        )
    }

    /// Sums flows to block-group pairs exactly.
    pub fn to_block_groups(&self) -> OdTable {
        let mut acc: BTreeMap<(OdPart, &str, &str), Vec<i64>> = BTreeMap::new();
        for f in &self.flows {
            let k = (
                f.part,
                &f.w_geocode[..f.w_geocode.len().min(12)],
                &f.h_geocode[..f.h_geocode.len().min(12)],
            );
            let e = acc.entry(k).or_insert_with(|| vec![0; self.columns.len()]);
            for (a, v) in e.iter_mut().zip(&f.values) {
                *a = a.checked_add(*v).expect("job counts fit in i64");
            }
        }
        OdTable {
            columns: self.columns.clone(),
            flows: acc
                .into_iter()
                .map(|((part, w, h), values)| OdFlow {
                    w_geocode: w.to_string(),
                    h_geocode: h.to_string(),
                    part,
                    values,
                })
                .collect(),
        }
    }
}

/// Rows of the block crosswalk, every column kept as text and as published:
/// `tabblk2020` holds the 2020 block code, also in a state whose county
/// codes changed after 2020, where the other tables hold converted codes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crosswalk {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// LODES for one state, filtered to the region.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LodesState {
    pub state: StateFips,
    pub year: u16,
    pub job_type: JobType,
    /// Release format from `version.txt`, for example `8.5`.
    pub release_format: String,
    /// Data vintage stamp from `version.txt`, for example `20261014_0725`.
    pub data_vintage: String,
    /// Jobs at workplace blocks in the region.
    pub wac_blocks: LodesTable,
    pub wac_block_groups: LodesTable,
    /// Jobs by home block in the region.
    pub rac_blocks: LodesTable,
    pub rac_block_groups: LodesTable,
    /// Flows from this state's files with the workplace or the home in the region.
    pub od: OdTable,
    /// Crosswalk rows for blocks in the region.
    pub crosswalk: Crosswalk,
}

/// LODES for every state the region touches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LodesRegion {
    pub states: Vec<LodesState>,
}

impl LodesRegion {
    /// A single job definition must cover each numerator and denominator.
    pub fn job_type(&self) -> Result<JobType> {
        let first = self
            .states
            .first()
            .ok_or_else(|| DataError::Invalid("the region's LODES data has no states".into()))?;
        if let Some(other) = self.states.iter().find(|s| s.job_type != first.job_type) {
            return Err(DataError::Invalid(format!(
                "LODES job types differ between {} ({}) and {} ({}). Use the same job type for every state.",
                first.state.name(),
                first.job_type.code(),
                other.state.name(),
                other.job_type.code()
            )));
        }
        Ok(first.job_type)
    }

    /// An OD comparison needs one year for all its study-state counts. This
    /// restriction does not apply to separate workplace sector estimates.
    pub fn commuting_basis(&self) -> Result<(JobType, u16)> {
        let job_type = self.job_type()?;
        let year = self.states[0].year;
        if self.states.iter().any(|s| s.year != year) {
            return Err(DataError::Invalid(format!(
                "LODES commuting data mix study years ({}). Use one year of {} flows and area counts in every study state.",
                self.years(),
                job_type.code()
            )));
        }
        Ok((job_type, year))
    }

    /// A cross-state region can contain more than one workplace vintage.
    pub fn years(&self) -> String {
        self.states
            .iter()
            .map(|s| s.year)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|y| y.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// LODES workplace jobs by block for one state, filtered to the region.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LodesWorkplace {
    pub state: StateFips,
    pub year: u16,
    pub job_type: JobType,
    /// Release format from `version.txt`, for example `8.5`.
    pub release_format: String,
    /// Data vintage stamp from `version.txt`.
    pub data_vintage: String,
    /// Jobs at workplace blocks in the region (15-digit 2020 block codes).
    pub wac_blocks: LodesTable,
}

/// What one state's LODES directory listings and version file show.
struct LodesAvail {
    st: StateFips,
    products: Vec<(&'static str, BTreeSet<u16>)>,
    listings: Vec<String>,
    release: String,
    vintage: String,
}

/// Each state's OD counts contribute to the other study states' resident
/// totals. The latest WAC year alone does not establish a common OD year.
fn commuting_year(avail: &[LodesAvail]) -> Result<u16> {
    let products = avail
        .iter()
        .flat_map(|a| &a.products)
        .map(|(_, years)| years);
    products.cloned().reduce(|a, b| a.intersection(&b).copied().collect())
        .and_then(|years| years.last().copied())
        .ok_or_else(|| DataError::Invalid(
            "No year has primary-job residence, workplace and both flow files for every study state.".into()))
}

/// Reads `version.txt`: returns (release format, data vintage stamp).
pub fn parse_version_txt(text: &str) -> (String, String) {
    let mut format = String::new();
    let mut vintage = String::new();
    for line in text.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("Data Vintage:") {
            vintage = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("Release Format Version") {
            format = v.trim().to_string();
        }
    }
    (format, vintage)
}

/// The year decision for one state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LodesYearDecision {
    pub year: u16,
    pub method: String,
    /// Plain-language notices for the app to show.
    pub notices: Vec<String>,
}

/// Chooses the LODES year for a state: the newest year in which every needed
/// file type exists, so jobs and flows describe the same year. `newest_any`
/// is the newest year seen in any file type in any state of the region.
pub fn choose_lodes_year(
    state_name: &str,
    products: &[(&str, BTreeSet<u16>)],
    newest_any: u16,
    request: YearChoice,
) -> Result<LodesYearDecision> {
    let mut common: Option<BTreeSet<u16>> = None;
    for (_, ys) in products {
        common = Some(match common {
            None => ys.clone(),
            Some(c) => c.intersection(ys).copied().collect(),
        });
    }
    let common = common.unwrap_or_default();
    let latest_common = common.iter().next_back().copied().ok_or_else(|| {
        DataError::Invalid(format!(
            "LODES has no year in which every needed file exists for {state_name}"
        ))
    })?;
    let mut notices = Vec::new();
    let describe_gaps = |year: u16| -> String {
        let lacking: Vec<String> = products
            .iter()
            .filter(|(_, ys)| ys.iter().next_back().copied().unwrap_or(0) < newest_any)
            .map(|(label, ys)| {
                format!(
                    "{label} (latest {})",
                    ys.iter().next_back().copied().unwrap_or(0)
                )
            })
            .collect();
        format!(
            "LODES for {state_name} uses {year}, not {newest_any}: {} not published for {state_name} \
             after {year}. All LODES files for {state_name} use {year} so jobs and flows describe the same year.",
            if lacking.is_empty() {
                "some files are".to_string()
            } else {
                format!("{} are", lacking.join(", "))
            }
        )
    };
    match request {
        YearChoice::Latest => {
            if latest_common < newest_any {
                notices.push(describe_gaps(latest_common));
            }
            Ok(LodesYearDecision {
                year: latest_common,
                method: if latest_common < newest_any {
                    format!(
                        "fallback: {latest_common} is the latest year with every needed LODES file for \
                         {state_name}; the newest LODES year in the region's listings is {newest_any}"
                    )
                } else {
                    format!(
                        "latest year with every needed LODES file for {state_name}, from the state's directory listings"
                    )
                },
                notices,
            })
        }
        YearChoice::Year(y) => {
            if common.contains(&y) {
                return Ok(LodesYearDecision {
                    year: y,
                    method: format!("year {y} set by the caller (override)"),
                    notices,
                });
            }
            let fallback = common.range(..y).next_back().copied().ok_or_else(|| {
                DataError::Invalid(format!(
                    "LODES has no {y} data for {state_name}, and no earlier year with every needed file"
                ))
            })?;
            notices.push(format!(
                "LODES for {state_name} uses {fallback}: the requested year {y} is not published for \
                 {state_name}, and {fallback} is the latest earlier year with every needed file."
            ));
            Ok(LodesYearDecision {
                year: fallback,
                method: format!(
                    "fallback: the caller asked for {y}, which {state_name} lacks; {fallback} is the latest earlier year available"
                ),
                notices,
            })
        }
    }
}

fn parse_err(file: &Path, msg: impl Into<String>) -> DataError {
    DataError::parse(file.display().to_string(), msg)
}

fn open_gz(path: &Path) -> Result<csv::Reader<GzDecoder<BufReader<File>>>> {
    let f = File::open(path).map_err(|e| DataError::io(path, &e))?;
    Ok(csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(GzDecoder::new(BufReader::new(f))))
}

fn count(field: &str, file: &Path, line: u64) -> Result<i64> {
    field
        .parse::<i64>()
        .ok()
        .filter(|&n| n >= 0)
        .ok_or_else(|| {
            parse_err(
                file,
                format!("line {line}: expected a nonnegative whole count, got {field:?}"),
            )
        })
}

fn require_total(headers: &csv::StringRecord, file: &Path, total: &str) -> Result<()> {
    if headers.iter().filter(|&field| field == total).count() != 1 {
        return Err(parse_err(
            file,
            format!("expected exactly one {total} job count column"),
        ));
    }
    Ok(())
}

/// Reads a WAC or RAC CSV, keeping rows whose geocode passes `keep`.
pub fn read_lodes_area_csv<R: Read>(
    rdr: csv::Reader<R>,
    file: &Path,
    geocode_column: &str,
    keep: &dyn Fn(&str) -> bool,
) -> Result<LodesTable> {
    read_lodes_area_csv_recoded(rdr, file, geocode_column, &CodeCrosswalk::none(), keep)
}

/// Adds together neighboring rows of a sorted list that share a geocode.
/// Two 2020 blocks can take one current code where county codes changed.
fn add_rows_with_one_code(rows: &mut Vec<LodesRow>) {
    rows.dedup_by(|later, first| {
        let same = later.geocode == first.geocode;
        if same {
            for (a, v) in first.values.iter_mut().zip(&later.values) {
                *a = a.checked_add(*v).expect("job counts fit in i64");
            }
        }
        same
    });
}

/// Adds together neighboring flows of a sorted list that share a part, a
/// workplace, and a home. Two 2020 blocks can take one current code where
/// county codes changed.
pub(crate) fn add_flows_with_one_code(flows: &mut Vec<OdFlow>) {
    flows.dedup_by(|later, first| {
        let same = later.part == first.part
            && later.w_geocode == first.w_geocode
            && later.h_geocode == first.h_geocode;
        if same {
            for (a, v) in first.values.iter_mut().zip(&later.values) {
                *a = a.checked_add(*v).expect("job counts fit in i64");
            }
        }
        same
    });
}

/// Reads a WAC or RAC CSV like [`read_lodes_area_csv`], converting each
/// block code to its current code with `xw` before `keep` sees it. Rows that
/// take the same current code are added together.
pub fn read_lodes_area_csv_recoded<R: Read>(
    mut rdr: csv::Reader<R>,
    file: &Path,
    geocode_column: &str,
    xw: &CodeCrosswalk,
    keep: &dyn Fn(&str) -> bool,
) -> Result<LodesTable> {
    let headers = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    if headers.get(0) != Some(geocode_column) {
        return Err(parse_err(
            file,
            format!("the first column is not {geocode_column}"),
        ));
    }
    require_total(&headers, file, "C000")?;
    let date_col = headers.iter().position(|h| h == "createdate");
    let value_cols: Vec<usize> = (1..headers.len())
        .filter(|&i| Some(i) != date_col)
        .collect();
    let columns: Vec<String> = value_cols.iter().map(|&i| headers[i].to_string()).collect();
    let mut rows = Vec::new();
    let mut dates = BTreeSet::new();
    let mut rec = csv::StringRecord::new();
    let mut line = 1u64;
    while rdr
        .read_record(&mut rec)
        .map_err(|e| parse_err(file, e.to_string()))?
    {
        line += 1;
        let g = xw
            .block(&rec[0])
            .map_err(|e| parse_err(file, format!("line {line}: {e}")))?;
        let g: &str = &g;
        if !keep(g) {
            continue;
        }
        if g.len() != 15 || !g.bytes().all(|b| b.is_ascii_digit()) {
            return Err(parse_err(
                file,
                format!("line {line}: {g:?} is not a 15-digit block code"),
            ));
        }
        let mut values = Vec::with_capacity(value_cols.len());
        for &i in &value_cols {
            values.push(count(&rec[i], file, line)?);
        }
        if let Some(d) = date_col {
            dates.insert(rec[d].to_string());
        }
        rows.push(LodesRow {
            geocode: g.to_string(),
            values,
        });
    }
    rows.sort_by(|a, b| a.geocode.cmp(&b.geocode));
    if !xw.is_empty() {
        add_rows_with_one_code(&mut rows);
    }
    Ok(LodesTable {
        geocode_column: geocode_column.to_string(),
        columns,
        rows,
        create_dates: dates.into_iter().collect(),
    })
}

/// Reads an OD CSV, keeping flows that pass `keep(workplace, home)`.
pub fn read_lodes_od_csv<R: Read>(
    rdr: csv::Reader<R>,
    file: &Path,
    part: OdPart,
    keep: &dyn Fn(&str, &str) -> bool,
) -> Result<OdTable> {
    read_lodes_od_csv_recoded(rdr, file, part, &CodeCrosswalk::none(), keep)
}

/// Reads an OD CSV like [`read_lodes_od_csv`], converting the workplace and
/// home block codes to their current codes with `xw` before `keep` sees
/// them. The flows are in file order; a caller that converts codes sorts
/// them and then adds flows that share both codes together.
pub fn read_lodes_od_csv_recoded<R: Read>(
    mut rdr: csv::Reader<R>,
    file: &Path,
    part: OdPart,
    xw: &CodeCrosswalk,
    keep: &dyn Fn(&str, &str) -> bool,
) -> Result<OdTable> {
    let headers = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    if headers.get(0) != Some("w_geocode") || headers.get(1) != Some("h_geocode") {
        return Err(parse_err(
            file,
            "the first columns are not w_geocode, h_geocode",
        ));
    }
    require_total(&headers, file, "S000")?;
    let date_col = headers.iter().position(|h| h == "createdate");
    let value_cols: Vec<usize> = (2..headers.len())
        .filter(|&i| Some(i) != date_col)
        .collect();
    let columns: Vec<String> = value_cols.iter().map(|&i| headers[i].to_string()).collect();
    let mut flows = Vec::new();
    let mut rec = csv::StringRecord::new();
    let mut line = 1u64;
    while rdr
        .read_record(&mut rec)
        .map_err(|e| parse_err(file, e.to_string()))?
    {
        line += 1;
        let not_placed = |e: DataError| parse_err(file, format!("line {line}: {e}"));
        let w = xw.block(&rec[0]).map_err(not_placed)?;
        let h = xw.block(&rec[1]).map_err(not_placed)?;
        if !keep(&w, &h) {
            continue;
        }
        for code in [&w, &h] {
            if code.len() != 15 || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Err(parse_err(
                    file,
                    format!("line {line}: {code:?} is not a 15-digit block code"),
                ));
            }
        }
        let mut values = Vec::with_capacity(value_cols.len());
        for &i in &value_cols {
            values.push(count(&rec[i], file, line)?);
        }
        flows.push(OdFlow {
            w_geocode: w.into_owned(),
            h_geocode: h.into_owned(),
            part,
            values,
        });
    }
    Ok(OdTable { columns, flows })
}

/// Reads the crosswalk, keeping rows whose `tabblk2020` passes `keep`.
pub fn read_lodes_crosswalk<R: Read>(
    mut rdr: csv::Reader<R>,
    file: &Path,
    keep: &dyn Fn(&str) -> bool,
) -> Result<Crosswalk> {
    let headers = rdr
        .headers()
        .map_err(|e| parse_err(file, e.to_string()))?
        .clone();
    let bcol = headers
        .iter()
        .position(|h| h == "tabblk2020")
        .ok_or_else(|| parse_err(file, "no tabblk2020 column"))?;
    let mut rows = Vec::new();
    let mut rec = csv::StringRecord::new();
    while rdr
        .read_record(&mut rec)
        .map_err(|e| parse_err(file, e.to_string()))?
    {
        if keep(&rec[bcol]) {
            rows.push(rec.iter().map(str::to_string).collect::<Vec<_>>());
        }
    }
    rows.sort_by(|a, b| a[bcol].cmp(&b[bcol]));
    Ok(Crosswalk {
        columns: headers.iter().map(str::to_string).collect(),
        rows,
    })
}

/// The file spec of a state's block crosswalk. `release` is the release
/// format (`8` when `version.txt` names none) and `data_vintage` the stamp
/// from `version.txt`.
fn crosswalk_spec(st: &StateFips, release: &str, data_vintage: &str) -> FileSpec {
    let s = st.usps_lower();
    let stem = format!("{s}_xwalk");
    let title = format!(
        "LODES {release} block crosswalk, {} (2020 census blocks)",
        st.name()
    );
    FileSpec {
        dataset_id: format!("lodes8-xwalk-{s}"),
        file_name: format!("{stem}.csv.gz"),
        url: format!("{LODES_ROOT}{s}/{stem}.csv.gz"),
        with_key: false,
        expect: Expect::Data,
        label: title.clone(),
        meta: lodes_meta(
            title,
            &stem,
            format!(
                "lodes{release}-{}",
                if data_vintage.is_empty() {
                    "unknown"
                } else {
                    data_vintage
                }
            ),
            format!(
                "the crosswalk has no data year; this is the copy in LODES release {release}, data vintage {data_vintage} (from version.txt)"
            ),
            release,
        ),
        checksum: Some(ChecksumSpec {
            url: format!("{LODES_ROOT}{s}/{stem}.csv.sha256sum"),
            covers_gunzipped: true,
        }),
    }
}

fn lodes_meta(
    title: String,
    file_stem: &str,
    vintage: String,
    method: String,
    release: &str,
) -> DatasetMeta {
    DatasetMeta {
        title,
        publisher: CENSUS_PUBLISHER.into(),
        license: CENSUS_TERMS.into(),
        // Format from https://lehd.ces.census.gov/data/ ("LEHD Data Citations").
        attribution: format!(
            "U.S. Census Bureau, \"{file_stem},\" LEHD Origin-Destination Employment Statistics, {release}, \
             https://lehd.ces.census.gov/data/lodes, accessed on {{accessed}}."
        ),
        vintage,
        vintage_method: method,
    }
}

impl DataSession {
    /// A state's LODES block crosswalk file, with the release format and
    /// the data vintage stamp from the state's `version.txt`. This is the
    /// file [`DataSession::lodes`] reads, fetched on its own for
    /// [`DataSession::code_crosswalk`].
    pub(crate) fn lodes_crosswalk_file(
        &mut self,
        st: &StateFips,
    ) -> Result<(CachedFile, String, String)> {
        let vurl = format!("{LODES_ROOT}{}/version.txt", st.usps_lower());
        let v = self.index_text(
            &vurl,
            &format!("LODES version file for {}", st.name()),
            Expect::Data,
        )?;
        let (release, vintage) = parse_version_txt(&v.text);
        let release = if release.is_empty() {
            "8".to_string()
        } else {
            release
        };
        let mut files = self.ensure_files(&[crosswalk_spec(st, &release, &vintage)])?;
        Ok((files.remove(0), release, vintage))
    }

    /// Listings and version files for every state in the region, and the
    /// newest year any of them lists.
    fn lodes_availability(
        &mut self,
        region: &Region,
        job_type: JobType,
    ) -> Result<(Vec<LodesAvail>, u16)> {
        let jt = job_type.code();
        let mut avail = Vec::new();
        let mut missing = Vec::new();
        for st in region.states() {
            let s = st.usps_lower();
            let mut products = Vec::new();
            let mut listings = Vec::new();
            for (label, dir, prefix) in [
                (
                    "workplace (WAC) files",
                    "wac",
                    format!("{s}_wac_S000_{jt}_"),
                ),
                (
                    "residence (RAC) files",
                    "rac",
                    format!("{s}_rac_S000_{jt}_"),
                ),
                (
                    "origin-destination main files",
                    "od",
                    format!("{s}_od_main_{jt}_"),
                ),
                (
                    "origin-destination aux files",
                    "od",
                    format!("{s}_od_aux_{jt}_"),
                ),
            ] {
                let url = format!("{LODES_ROOT}{s}/{dir}/");
                let listing = self.index_text(
                    &url,
                    &format!("LODES {dir} listing for {}", st.name()),
                    Expect::Html,
                );
                let l = match listing {
                    Err(DataError::MissingFromCache { items }) => {
                        if !missing
                            .iter()
                            .any(|item: &crate::error::MissingItem| item.url == url)
                        {
                            missing.extend(items);
                        }
                        continue;
                    }
                    other => other?,
                };
                products.push((label, years_matching(&l.names(), &prefix, ".csv.gz")));
                let d = l.describe();
                if !listings.contains(&d) {
                    listings.push(d);
                }
            }
            let vurl = format!("{LODES_ROOT}{s}/version.txt");
            let version = self.index_text(
                &vurl,
                &format!("LODES version file for {}", st.name()),
                Expect::Data,
            );
            let v = match version {
                Err(DataError::MissingFromCache { items }) => {
                    missing.extend(items);
                    continue;
                }
                other => other?,
            };
            let (release, vintage) = parse_version_txt(&v.text);
            avail.push(LodesAvail {
                st,
                products,
                listings,
                release,
                vintage,
            });
        }
        if !missing.is_empty() {
            return Err(DataError::MissingFromCache { items: missing });
        }
        let newest_any = avail
            .iter()
            .flat_map(|a| {
                a.products
                    .iter()
                    .filter_map(|(_, ys)| ys.iter().next_back().copied())
            })
            .max()
            .unwrap_or(0);
        Ok((avail, newest_any))
    }

    /// LODES workplace area characteristics (jobs by workplace block) for
    /// each state in the region, without the residence, origin-destination,
    /// and crosswalk files. The year follows the same rule as
    /// [`DataSession::lodes`] (the newest year in which every file type
    /// exists for the state), so jobs agree with flows fetched later.
    pub fn lodes_workplace(
        &mut self,
        region: &Region,
        opts: LodesOptions,
    ) -> Result<Vec<LodesWorkplace>> {
        let jt = opts.job_type.code();
        let (avail, newest_any) = self.lodes_availability(region, opts.job_type)?;
        // Read after the first state's files are in the cache, so a plan
        // of what to download lists those files with the crosswalk.
        let mut codes: Option<CodeCrosswalk> = None;
        let mut out = Vec::new();
        for a in avail {
            let st = a.st;
            let s = st.usps_lower();
            let dec = choose_lodes_year(st.name(), &a.products, newest_any, opts.year)?;
            for n in &dec.notices {
                self.add_notice(&format!("lodes8-{s}"), Severity::Warning, n.clone());
            }
            let y = dec.year;
            let release = if a.release.is_empty() {
                "8".to_string()
            } else {
                a.release.clone()
            };
            let stem = format!("{s}_wac_S000_{jt}_{y}");
            let title = format!(
                "LODES {release} workplace area characteristics, {}, {y}, {}",
                st.name(),
                opts.job_type.describe()
            );
            let spec = FileSpec {
                dataset_id: format!("lodes8-wac-{s}-S000-{jt}"),
                file_name: format!("{stem}.csv.gz"),
                url: format!("{LODES_ROOT}{s}/wac/{stem}.csv.gz"),
                with_key: false,
                expect: Expect::Data,
                label: title.clone(),
                meta: lodes_meta(
                    title,
                    &stem,
                    y.to_string(),
                    format!("{}; listings: {}", dec.method, a.listings.join("; ")),
                    &release,
                ),
                checksum: Some(ChecksumSpec {
                    url: format!("{LODES_ROOT}{s}/wac/{stem}.csv.sha256sum"),
                    covers_gunzipped: true,
                }),
            };
            let files = self.ensure_files(&[spec]);
            let files = match codes {
                Some(_) => files?,
                None => {
                    let (files, xw) = with_crosswalk(files, self.code_crosswalk(region))?;
                    codes = Some(xw);
                    files
                }
            };
            let xw = codes.as_ref().expect("read with the first state");
            let keep = |g: &str| region.contains_geoid(g);
            let wac = read_lodes_area_csv_recoded(
                open_gz(&files[0].path)?,
                &files[0].path,
                "w_geocode",
                xw,
                &keep,
            )?;
            out.push(LodesWorkplace {
                state: st,
                year: y,
                job_type: opts.job_type,
                release_format: a.release,
                data_vintage: a.vintage,
                wac_blocks: wac,
            });
        }
        Ok(out)
    }

    /// LODES WAC, RAC, OD (main and aux), and crosswalk for each state in the
    /// region, filtered to the region.
    pub fn lodes(&mut self, region: &Region, opts: LodesOptions) -> Result<LodesRegion> {
        self.read_lodes_region(region, opts, false)
    }

    /// Primary jobs, using one common comparison year across study states.
    /// Outbound-only states with older observations are reported separately.
    pub fn commuting_lodes(&mut self, region: &Region) -> Result<LodesRegion> {
        self.read_lodes_region(region, LodesOptions::commuting(), true)
    }

    fn read_lodes_region(
        &mut self,
        region: &Region,
        opts: LodesOptions,
        commuting: bool,
    ) -> Result<LodesRegion> {
        let jt = opts.job_type.code();
        let (avail, newest_any) = self.lodes_availability(region, opts.job_type)?;
        let common = if commuting && avail.len() > 1 {
            let year = commuting_year(&avail)?;
            if year < newest_any {
                self.add_notice("lodes8-commuting", Severity::Warning, format!(
                    "Commutes use {year}, the latest year with primary-job counts and flows in every study state. Some individual files extend to {newest_any}. Employment by sector uses each state's latest complete all-jobs data."
                ));
            }
            Some(year)
        } else {
            None
        };
        // 2. Resolve all study-state files before reading any tables.
        let mut pending = Vec::new();
        let mut missing = Vec::new();
        for a in avail {
            let st = a.st;
            let s = st.usps_lower();
            let dec = match common {
                Some(year) => LodesYearDecision {
                    year,
                    method:
                        "latest common year for primary-job counts and OD flows in all study states"
                            .into(),
                    notices: Vec::new(),
                },
                None => choose_lodes_year(st.name(), &a.products, newest_any, opts.year)?,
            };
            for n in &dec.notices {
                self.add_notice(&format!("lodes8-{s}"), Severity::Warning, n.clone());
            }
            let y = dec.year;
            let method = format!("{}; listings: {}", dec.method, a.listings.join("; "));
            let release = if a.release.is_empty() {
                "8".to_string()
            } else {
                a.release.clone()
            };
            let mk = |dataset_id: String,
                      dir: &str,
                      stem: String,
                      title: String,
                      vintage: String,
                      method: String| FileSpec {
                dataset_id,
                file_name: format!("{stem}.csv.gz"),
                url: format!("{LODES_ROOT}{s}/{dir}{stem}.csv.gz"),
                with_key: false,
                expect: Expect::Data,
                label: title.clone(),
                meta: lodes_meta(title, &stem, vintage, method, &release),
                checksum: Some(ChecksumSpec {
                    url: format!("{LODES_ROOT}{s}/{dir}{stem}.csv.sha256sum"),
                    covers_gunzipped: true,
                }),
            };
            let name = st.name();
            let specs = vec![
                mk(
                    format!("lodes8-wac-{s}-S000-{jt}"),
                    "wac/",
                    format!("{s}_wac_S000_{jt}_{y}"),
                    format!(
                        "LODES {release} workplace area characteristics, {name}, {y}, {}",
                        opts.job_type.describe()
                    ),
                    y.to_string(),
                    method.clone(),
                ),
                mk(
                    format!("lodes8-rac-{s}-S000-{jt}"),
                    "rac/",
                    format!("{s}_rac_S000_{jt}_{y}"),
                    format!(
                        "LODES {release} residence area characteristics, {name}, {y}, {}",
                        opts.job_type.describe()
                    ),
                    y.to_string(),
                    method.clone(),
                ),
                mk(
                    format!("lodes8-od-main-{s}-{jt}"),
                    "od/",
                    format!("{s}_od_main_{jt}_{y}"),
                    format!(
                        "LODES {release} origin-destination, main (home and work in {name}), {y}, {}",
                        opts.job_type.describe()
                    ),
                    y.to_string(),
                    method.clone(),
                ),
                mk(
                    format!("lodes8-od-aux-{s}-{jt}"),
                    "od/",
                    format!("{s}_od_aux_{jt}_{y}"),
                    format!(
                        "LODES {release} origin-destination, aux (work in {name}, home in another state), {y}, {}",
                        opts.job_type.describe()
                    ),
                    y.to_string(),
                    method.clone(),
                ),
                crosswalk_spec(&st, &release, &a.vintage),
            ];
            // Plan on the whole study area. Asking one state at a time
            // could select a later year and advertise the wrong files.
            match self.ensure_files(&specs) {
                Err(DataError::MissingFromCache { items }) => missing.extend(items),
                other => pending.push((st, y, a.release, a.vintage, other?)),
            }
        }
        let ready = if missing.is_empty() {
            Ok(pending)
        } else {
            Err(DataError::MissingFromCache { items: missing })
        };
        let (pending, codes) = with_crosswalk(ready, self.code_crosswalk(region))?;
        let xw = &codes;
        let mut states = Vec::new();
        for (st, y, release_format, data_vintage, files) in pending {
            let name = st.name();
            let s = st.usps_lower();
            let keep = |g: &str| region.contains_geoid(g);
            let wac = read_lodes_area_csv_recoded(
                open_gz(&files[0].path)?,
                &files[0].path,
                "w_geocode",
                xw,
                &keep,
            )?;
            let rac = read_lodes_area_csv_recoded(
                open_gz(&files[1].path)?,
                &files[1].path,
                "h_geocode",
                xw,
                &keep,
            )?;
            let keep_od = |w: &str, h: &str| region.contains_geoid(w) || region.contains_geoid(h);
            let mut od = read_lodes_od_csv_recoded(
                open_gz(&files[2].path)?,
                &files[2].path,
                OdPart::Main,
                xw,
                &keep_od,
            )?;
            let aux = read_lodes_od_csv_recoded(
                open_gz(&files[3].path)?,
                &files[3].path,
                OdPart::Aux,
                xw,
                &keep_od,
            )?;
            if aux.columns != od.columns {
                return Err(parse_err(
                    &files[3].path,
                    "the aux file's columns differ from the main file's",
                ));
            }
            od.flows.extend(aux.flows);
            od.flows.sort_by(|a, b| {
                (a.part, &a.w_geocode, &a.h_geocode).cmp(&(b.part, &b.w_geocode, &b.h_geocode))
            });
            if !xw.is_empty() {
                add_flows_with_one_code(&mut od.flows);
            }
            // The crosswalk's rows stay as published; a row is in the region
            // when its block's current code is.
            let keep_row = |b: &str| xw.block(b).is_ok_and(|c| region.contains_geoid(&c));
            let crosswalk =
                read_lodes_crosswalk(open_gz(&files[4].path)?, &files[4].path, &keep_row)?;
            self.add_notice(
                &format!("lodes8-od-{s}"),
                Severity::Info,
                format!(
                    "LODES {y} flows for jobs in {name} cover {} ({}). The main file covers homes in the same state. \
                     The auxiliary file covers homes in other states. A separate step reads other states' auxiliary \
                     files for residents who work outside the study states.",
                    opts.job_type.describe(), opts.job_type.code()
                ),
            );
            states.push(LodesState {
                state: st,
                year: y,
                job_type: opts.job_type,
                release_format,
                data_vintage,
                wac_block_groups: wac.to_block_groups(),
                wac_blocks: wac,
                rac_block_groups: rac.to_block_groups(),
                rac_blocks: rac,
                od,
                crosswalk,
            });
        }
        Ok(LodesRegion { states })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commuting_uses_the_newest_year_in_every_regional_file() {
        let state = |id: &str, years: &[u16], aux: &[u16]| LodesAvail {
            st: StateFips::new(id).unwrap(),
            products: vec![
                ("WAC", years.iter().copied().collect()),
                ("RAC", [2020, 2021, 2022, 2023, 2024].into()),
                ("OD main", years.iter().copied().collect()),
                ("OD aux", aux.iter().copied().collect()),
            ],
            release: String::new(),
            vintage: String::new(),
            listings: Vec::new(),
        };
        let mi = || state("26", &[2020, 2021], &[2020, 2021]);
        let oh = || state("39", &[2020, 2021, 2024], &[2020, 2021, 2024]);
        assert_eq!(commuting_year(&[mi(), oh()]).unwrap(), 2021);
        assert_eq!(commuting_year(&[oh(), mi()]).unwrap(), 2021);
        assert_eq!(
            commuting_year(&[mi(), state("39", &[2020, 2021, 2024], &[2020, 2024])]).unwrap(),
            2020
        );
        assert!(commuting_year(&[mi(), state("39", &[2024], &[2024])]).is_err());
    }

    fn rdr(text: &str) -> csv::Reader<&[u8]> {
        csv::ReaderBuilder::new().from_reader(text.as_bytes())
    }

    const WAC: &str = "w_geocode,C000,CA01,CNS01,createdate\n\
        500070001001000,3,1,0,20261014\n\
        500070001001001,4,2,4,20261014\n\
        500070001002000,10,5,1,20261014\n\
        500110001001000,99,9,9,20261014\n";

    #[test]
    fn area_table_filters_and_aggregates_exactly() {
        let p = Path::new("wac.csv");
        let t = read_lodes_area_csv(rdr(WAC), p, "w_geocode", &|g| g.starts_with("50007")).unwrap();
        assert_eq!(t.columns, vec!["C000", "CA01", "CNS01"]);
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.create_dates, vec!["20261014"]);
        let bg = t.to_block_groups();
        assert_eq!(bg.rows.len(), 2);
        assert_eq!(bg.rows[0].geocode, "500070001001");
        assert_eq!(bg.rows[0].values, vec![7, 3, 4]);
        assert_eq!(bg.total("C000"), Some(17));
        assert_eq!(bg.total("C000"), t.total("C000"));
        // Large counts stay exact (beyond f32 and near f64 limits).
        let big = "w_geocode,C000\n500070001001000,9007199254740993\n500070001001001,1\n";
        let t = read_lodes_area_csv(rdr(big), p, "w_geocode", &|_| true).unwrap();
        assert_eq!(t.to_block_groups().rows[0].values[0], 9_007_199_254_740_994);
    }

    #[test]
    fn area_table_rejects_bad_rows() {
        let p = Path::new("wac.csv");
        let bad = "w_geocode,C000\n500070001001000,3.5\n";
        assert!(read_lodes_area_csv(rdr(bad), p, "w_geocode", &|_| true).is_err());
        let short = "w_geocode,C000\n5000700010010,3\n";
        assert!(read_lodes_area_csv(rdr(short), p, "w_geocode", &|_| true).is_err());
        assert!(read_lodes_area_csv(rdr(WAC), p, "h_geocode", &|_| true).is_err());
    }

    #[test]
    fn od_keeps_either_end_and_aggregates() {
        let od = "w_geocode,h_geocode,S000,SA01,createdate\n\
            500070001001000,500070001001001,2,1,20261014\n\
            500070001001000,500110001001000,3,0,20261014\n\
            500110001001000,500070001002000,4,4,20261014\n\
            500110001001000,500110001001001,5,5,20261014\n";
        let keep = |w: &str, h: &str| w.starts_with("50007") || h.starts_with("50007");
        let t = read_lodes_od_csv(rdr(od), Path::new("od.csv"), OdPart::Main, &keep).unwrap();
        assert_eq!(t.flows.len(), 3);
        assert_eq!(
            t.total_where("S000", |f| f.w_geocode.starts_with("50007")),
            Some(5)
        );
        assert_eq!(
            t.total_where("S000", |f| f.h_geocode.starts_with("50007")),
            Some(6)
        );
        let bg = t.to_block_groups();
        assert_eq!(bg.flows[0].w_geocode, "500070001001");
        assert_eq!(bg.total_where("S000", |_| true), Some(9));
    }

    #[test]
    fn crosswalk_and_version() {
        let xw = "tabblk2020,st,cty,bgrp\n500110001001000,50,50011,500110001001\n500070001001000,50,50007,500070001001\n";
        let c =
            read_lodes_crosswalk(rdr(xw), Path::new("x.csv"), &|b| b.starts_with("50007")).unwrap();
        assert_eq!(
            c.rows,
            vec![vec!["500070001001000", "50", "50007", "500070001001"]]
        );
        let v = "LEHD Origin-Destination Employment Statistics (LODES)\nVT (Vermont)\nData Vintage: 20261014_0725\nRelease Format Version 8.5\n";
        assert_eq!(
            parse_version_txt(v),
            ("8.5".to_string(), "20261014_0725".to_string())
        );
    }

    #[test]
    fn required_job_counts_and_od_block_ids_are_checked_before_aggregation() {
        let p = Path::new("incomplete.csv");
        for header in ["h_geocode,CA01", "w_geocode,C000,C000"] {
            let name = header.split(',').next().unwrap();
            let err = read_lodes_area_csv(rdr(header), p, name, &|_| true).unwrap_err();
            assert!(err.to_string().contains("C000"));
        }
        for (rows, why) in [
            ("SA01\n", "S000"),
            ("S000,S000\n", "S000"),
            ("S000\n500070001001001,123,10\n", "15-digit"),
            ("S000\n500070001001001,500070001001002,-1\n", "nonnegative"),
        ] {
            let data = format!("w_geocode,h_geocode,{rows}");
            let err = read_lodes_od_csv(rdr(&data), p, OdPart::Main, &|_, _| true).unwrap_err();
            assert!(err.to_string().contains(why), "{err}");
        }
    }

    /// A workplace file as LODES publishes Connecticut: former counties.
    const CT_WAC: &str = "w_geocode,C000,CA01,createdate\n\
        090159003001000,40,4,20261014\n\
        090159001001001,7,2,20261014\n\
        090119901000005,3,1,20261014\n\
        090139002001000,5,5,20261014\n\
        090079901000005,2,0,20261014\n\
        090159001001000,11,1,20261014\n";

    #[test]
    fn area_rows_of_a_changed_state_are_read_by_current_county() {
        let xw = crate::county_change::tests::sample();
        let p = Path::new("ct_wac.csv");
        let read = |xw: &CodeCrosswalk, county: &'static str| {
            read_lodes_area_csv_recoded(rdr(CT_WAC), p, "w_geocode", xw, &|g| g.starts_with(county))
                .unwrap()
        };
        // Planning region 09150 takes blocks of former counties 09013 and
        // 09015, and leaves the rest of 09015 to 09180.
        let t = read(&xw, "09150");
        let got: Vec<(&str, i64)> = t
            .rows
            .iter()
            .map(|r| (r.geocode.as_str(), r.values[0]))
            .collect();
        assert_eq!(
            got,
            [
                ("091509001001000", 11),
                ("091509001001001", 7),
                ("091509002001000", 5)
            ]
        );
        assert_eq!(t.total("C000"), Some(23));
        // The block groups are current block groups.
        let bg = t.to_block_groups();
        assert_eq!(bg.rows[0].geocode, "091509001001");
        assert_eq!(bg.rows[0].values, vec![18, 3]);
        assert_eq!(read(&xw, "09180").total("C000"), Some(40));
        // Two 2020 blocks with one current code are added together.
        let t = read(&xw, "09130");
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].geocode, "091309901000005");
        assert_eq!(t.rows[0].values, vec![5, 1]);
        // Every job in the file is in one current county.
        assert_eq!(read(&xw, "09").total("C000"), Some(68));

        // Without the crosswalk the planning region has no row at all (the
        // zero-jobs build reviewers saw), and the former county is as
        // published.
        let none = CodeCrosswalk::none();
        assert!(read(&none, "09150").rows.is_empty());
        assert_eq!(read(&none, "09015").total("C000"), Some(58));
    }

    #[test]
    fn a_block_the_crosswalk_cannot_place_stops_the_read() {
        let xw = crate::county_change::tests::sample();
        let wac = "w_geocode,C000\n090159001001000,1\n090159001001999,1\n";
        let e =
            read_lodes_area_csv_recoded(rdr(wac), Path::new("w.csv"), "w_geocode", &xw, &|_| true)
                .unwrap_err()
                .to_string();
        assert!(e.contains("line 3") && e.contains("090159001001999"), "{e}");
        let od = "w_geocode,h_geocode,S000\n090159001001000,090159001001999,1\n";
        let e =
            read_lodes_od_csv_recoded(rdr(od), Path::new("od.csv"), OdPart::Main, &xw, &|_, _| {
                false
            })
            .unwrap_err()
            .to_string();
        assert!(e.contains("line 2"), "{e}");
    }

    #[test]
    fn flows_of_a_changed_state_are_read_by_current_county_at_both_ends() {
        let xw = crate::county_change::tests::sample();
        // Workplace and home in Connecticut, and a Vermont workplace with a
        // Connecticut home (another state's aux file names the home by its
        // 2020 code too).
        let od = "w_geocode,h_geocode,S000,SA01,createdate\n\
            090159003001000,090159001001000,4,1,20261014\n\
            090159001001000,090139002001000,2,2,20261014\n\
            090159001001001,090079901000005,1,0,20261014\n\
            090159001001001,090119901000005,6,1,20261014\n\
            500070001001000,090159001001001,9,3,20261014\n\
            500070001001000,090159003001000,8,8,20261014\n";
        let keep = |w: &str, h: &str| w.starts_with("09150") || h.starts_with("09150");
        let mut t =
            read_lodes_od_csv_recoded(rdr(od), Path::new("od.csv"), OdPart::Main, &xw, &keep)
                .unwrap();
        t.flows.sort_by(|a, b| {
            (a.part, &a.w_geocode, &a.h_geocode).cmp(&(b.part, &b.w_geocode, &b.h_geocode))
        });
        add_flows_with_one_code(&mut t.flows);
        let got: Vec<(&str, &str, i64)> = t
            .flows
            .iter()
            .map(|f| (f.w_geocode.as_str(), f.h_geocode.as_str(), f.values[0]))
            .collect();
        assert_eq!(
            got,
            [
                ("091509001001000", "091509002001000", 2),
                // Two home blocks with one current code: 1 + 6.
                ("091509001001001", "091309901000005", 7),
                ("091809003001000", "091509001001000", 4),
                // The Vermont code is untouched; the home is converted.
                ("500070001001000", "091509001001001", 9),
            ]
        );
        assert_eq!(t.flows[1].values, vec![7, 1]);
        // Live and work inside 09150.
        assert_eq!(
            t.total_where("S000", |f| f.w_geocode.starts_with("09150")
                && f.h_geocode.starts_with("09150")),
            Some(2)
        );
        // Without the crosswalk no flow touches the planning region.
        let none = CodeCrosswalk::none();
        let t = read_lodes_od_csv_recoded(rdr(od), Path::new("od.csv"), OdPart::Main, &none, &keep)
            .unwrap();
        assert!(t.flows.is_empty());
        // Flows of different parts are never added together.
        let mut two = vec![
            OdFlow {
                w_geocode: "a".into(),
                h_geocode: "b".into(),
                part: OdPart::Main,
                values: vec![1],
            },
            OdFlow {
                w_geocode: "a".into(),
                h_geocode: "b".into(),
                part: OdPart::Aux,
                values: vec![2],
            },
        ];
        add_flows_with_one_code(&mut two);
        assert_eq!(two.len(), 2);
    }

    #[test]
    fn crosswalk_spec_is_the_file_lodes_reads() {
        let st = StateFips::new("09").unwrap();
        let spec = crosswalk_spec(&st, "8.5", "20261014_0725");
        assert_eq!(spec.dataset_id, "lodes8-xwalk-ct");
        assert_eq!(spec.file_name, "ct_xwalk.csv.gz");
        assert_eq!(
            spec.url,
            "https://lehd.ces.census.gov/data/lodes/LODES8/ct/ct_xwalk.csv.gz"
        );
        assert_eq!(spec.meta.vintage, "lodes8.5-20261014_0725");
        assert_eq!(
            spec.checksum.as_ref().unwrap().url,
            "https://lehd.ces.census.gov/data/lodes/LODES8/ct/ct_xwalk.csv.sha256sum"
        );
        assert_eq!(crosswalk_spec(&st, "8", "").meta.vintage, "lodes8-unknown");
    }

    fn years(r: std::ops::RangeInclusive<u16>) -> BTreeSet<u16> {
        r.collect()
    }

    #[test]
    fn michigan_style_fallback() {
        // Michigan: WAC and OD end in 2021, RAC runs to 2024.
        let products = vec![
            ("workplace (WAC) files", years(2002..=2021)),
            ("residence (RAC) files", years(2002..=2024)),
            ("origin-destination main files", years(2002..=2021)),
            ("origin-destination aux files", years(2002..=2021)),
        ];
        let d = choose_lodes_year("Michigan", &products, 2024, YearChoice::Latest).unwrap();
        assert_eq!(d.year, 2021);
        assert_eq!(d.notices.len(), 1);
        assert!(
            d.notices[0].contains("workplace (WAC) files (latest 2021)"),
            "{}",
            d.notices[0]
        );
        assert!(!d.notices[0].contains("residence"));
        assert!(d.method.starts_with("fallback"));
    }

    #[test]
    fn alaska_and_override_cases() {
        let products = vec![
            ("workplace (WAC) files", years(2002..=2016)),
            ("residence (RAC) files", years(2002..=2024)),
            ("origin-destination main files", years(2002..=2016)),
            ("origin-destination aux files", years(2002..=2016)),
        ];
        let d = choose_lodes_year("Alaska", &products, 2024, YearChoice::Latest).unwrap();
        assert_eq!(d.year, 2016);
        // Override to an available year: no notice.
        let d = choose_lodes_year("Alaska", &products, 2024, YearChoice::Year(2010)).unwrap();
        assert_eq!((d.year, d.notices.len()), (2010, 0));
        // Override to a missing year: latest earlier year, with a notice.
        let d = choose_lodes_year("Alaska", &products, 2024, YearChoice::Year(2020)).unwrap();
        assert_eq!(d.year, 2016);
        assert_eq!(d.notices.len(), 1);
        assert!(choose_lodes_year("Alaska", &products, 2024, YearChoice::Year(2001)).is_err());
        // A complete state gets no notice.
        let full = vec![("a", years(2002..=2024)), ("b", years(2002..=2024))];
        let d = choose_lodes_year("Vermont", &full, 2024, YearChoice::Latest).unwrap();
        assert_eq!((d.year, d.notices.len()), (2024, 0));
    }
}

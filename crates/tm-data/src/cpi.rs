//! Consumer Price Index for All Urban Consumers (CPI-U), U.S. city average,
//! all items, not seasonally adjusted: BLS series `CUUR0000SA0`. Travel
//! models use it to move dollar amounts between years; the MTC model pack
//! expects household income in year-2000 dollars.
//!
//! **Source.** The Bureau of Labor Statistics flat file
//! `https://download.bls.gov/pub/time.series/cu/cu.data.1.AllItems` (no key,
//! about 2.7 MB, tab-delimited, every all-items CPI series with monthly
//! values and the annual average as period `M13`). Checked 2026-11-15:
//! HTTP 200 with this crate's generic User-Agent, Last-Modified
//! 2026-11-10. The BLS public API v1 also needs no key, but a plain GET
//! returns only the latest three years, and this crate's transport sends
//! GET requests only.
//!
//! **Behavior.**
//! - Online, the file is downloaded once per span of years asked for and
//!   cached.
//! - A year whose annual average BLS has not published yet (the current
//!   year, until the January release) is computed as the mean of the
//!   months published so far, rounded to three decimals, with a warning.
//! - Offline with nothing cached, or when BLS cannot be reached, the
//!   built-in table [`BUILTIN_CPI_U`] is used, with a notice. A year outside
//!   it is an error.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::cache::NetworkMode;
use crate::error::{DataError, Result};
use crate::fetch::Expect;
use crate::provenance::{DatasetMeta, Severity};
use crate::session::{DataSession, FileSpec};
use crate::vintage::Vintage;

/// CPI-U, U.S. city average, all items, 1982-84=100, not seasonally adjusted.
pub const CPI_U_SERIES: &str = "CUUR0000SA0";

/// The BLS flat file holding every all-items CPI series.
pub const BLS_CU_ALL_ITEMS_URL: &str =
    "https://download.bls.gov/pub/time.series/cu/cu.data.1.AllItems";

/// Publisher name for BLS sources.
pub const BLS_PUBLISHER: &str = "U.S. Bureau of Labor Statistics";

/// Terms for BLS data.
pub const BLS_TERMS: &str = "Public domain in the United States: a work of the U.S. Government, not \
     subject to copyright (17 U.S.C. 105). BLS asks users to cite it as the source.";

/// Annual averages of series `CUUR0000SA0`, 2000 to 2025, read from
/// `cu.data.1.AllItems` (period `M13`) on 2026-11-15 (file Last-Modified
/// 2026-11-10). Used only when the file cannot be read. BLS does not revise
/// the not-seasonally-adjusted CPI-U once published.
pub const BUILTIN_CPI_U: [(u16, f64); 26] = [
    (2000, 172.2),
    (2001, 177.1),
    (2002, 179.9),
    (2003, 184.0),
    (2004, 188.9),
    (2005, 195.3),
    (2006, 201.6),
    (2007, 207.342),
    (2008, 215.303),
    (2009, 214.537),
    (2010, 218.056),
    (2011, 224.939),
    (2012, 229.594),
    (2013, 232.957),
    (2014, 236.736),
    (2015, 237.017),
    (2016, 240.007),
    (2017, 245.120),
    (2018, 251.107),
    (2019, 255.657),
    (2020, 258.811),
    (2021, 270.970),
    (2022, 292.655),
    (2023, 304.702),
    (2024, 313.689),
    (2025, 321.943),
];

/// Where one year's value came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CpiBasis {
    /// The annual average BLS published (period M13).
    PublishedAnnualAverage,
    /// BLS has not published the annual average; the mean of the monthly
    /// values published so far.
    MeanOfMonths { months: u8 },
    /// The built-in table, because the BLS file could not be read.
    BuiltIn,
}

/// One year's index value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CpiYear {
    pub year: u16,
    pub value: f64,
    pub basis: CpiBasis,
}

/// CPI-U values for the years asked for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CpiU {
    pub series_id: String,
    pub years: BTreeMap<u16, CpiYear>,
    /// Plain-language account of the source, for the planner.
    pub source: String,
}

impl CpiU {
    pub fn value(&self, year: u16) -> Option<f64> {
        self.years.get(&year).map(|y| y.value)
    }

    /// The factor that converts dollars of `from` into dollars of `to`:
    /// CPI(to) / CPI(from).
    pub fn factor(&self, from: u16, to: u16) -> Option<f64> {
        Some(self.value(to)? / self.value(from)?)
    }
}

/// Monthly values and the annual average for one year of one series.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CpiYearData {
    pub annual: Option<f64>,
    /// Month (1 to 12) to value.
    pub months: BTreeMap<u8, f64>,
}

/// Reads one series from a BLS `time.series` data file (tab-delimited:
/// `series_id`, `year`, `period`, `value`, `footnote_codes`).
pub fn parse_bls_series(
    text: &str,
    file: &str,
    series: &str,
) -> Result<BTreeMap<u16, CpiYearData>> {
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| DataError::parse(file, "the file is empty"))?;
    let h: Vec<&str> = header.split('\t').map(str::trim).collect();
    if h.len() < 4 || h[..4] != ["series_id", "year", "period", "value"] {
        return Err(DataError::parse(
            file,
            format!("unexpected header {header:?}; expected series_id, year, period, value"),
        ));
    }
    let mut out: BTreeMap<u16, CpiYearData> = BTreeMap::new();
    for (i, line) in lines.enumerate() {
        let f: Vec<&str> = line.split('\t').map(str::trim).collect();
        if f.first() != Some(&series) {
            continue;
        }
        let bad = || DataError::parse(file, format!("line {}: {line:?}", i + 2));
        if f.len() < 4 {
            return Err(bad());
        }
        let year: u16 = f[1].parse().map_err(|_| bad())?;
        let Ok(value) = f[3].parse::<f64>() else {
            // BLS writes "-" for a month it could not collect (for example
            // October 2025, during the lapse in appropriations).
            continue;
        };
        let e = out.entry(year).or_default();
        match f[2] {
            "M13" => e.annual = Some(value),
            p if p.len() == 3 && p.starts_with('M') => {
                let m: u8 = p[1..].parse().map_err(|_| bad())?;
                if (1..=12).contains(&m) {
                    e.months.insert(m, value);
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return Err(DataError::parse(
            file,
            format!("series {series} is not in the file"),
        ));
    }
    Ok(out)
}

/// The value for `year` from parsed data: the published annual average, or
/// the mean of the published months (rounded to three decimals, as BLS
/// rounds its annual averages).
pub fn year_value(data: &BTreeMap<u16, CpiYearData>, year: u16) -> Option<CpiYear> {
    let d = data.get(&year)?;
    if let Some(a) = d.annual {
        return Some(CpiYear {
            year,
            value: a,
            basis: CpiBasis::PublishedAnnualAverage,
        });
    }
    if d.months.is_empty() {
        return None;
    }
    let sum: f64 = d.months.values().sum();
    let mean = sum / d.months.len() as f64;
    Some(CpiYear {
        year,
        value: (mean * 1000.0).round() / 1000.0,
        basis: CpiBasis::MeanOfMonths {
            months: d.months.len() as u8,
        },
    })
}

fn builtin(year: u16) -> Option<CpiYear> {
    BUILTIN_CPI_U
        .iter()
        .find(|(y, _)| *y == year)
        .map(|&(y, v)| CpiYear {
            year: y,
            value: v,
            basis: CpiBasis::BuiltIn,
        })
}

impl DataSession {
    /// CPI-U annual values for each year asked for.
    pub fn cpi_u(&mut self, years: &[u16]) -> Result<CpiU> {
        let (Some(&lo), Some(&hi)) = (years.iter().min(), years.iter().max()) else {
            return Err(DataError::Invalid("no CPI-U years were asked for".into()));
        };
        let span = Vintage::span(lo, hi);
        let spec = FileSpec {
            dataset_id: "bls-cpi-u".into(),
            file_name: "cu.data.1.AllItems".into(),
            url: BLS_CU_ALL_ITEMS_URL.into(),
            with_key: false,
            expect: Expect::Data,
            label: "BLS CPI-U all-items series".into(),
            meta: DatasetMeta {
                title: "Consumer Price Index for All Urban Consumers (CPI-U), all items series (cu.data.1.AllItems)"
                    .into(),
                publisher: BLS_PUBLISHER.into(),
                license: BLS_TERMS.into(),
                attribution: "Source: U.S. Bureau of Labor Statistics, Consumer Price Index for All Urban \
                              Consumers (CPI-U), U.S. city average, all items, series CUUR0000SA0."
                    .into(),
                vintage: span.label(),
                vintage_method: format!(
                    "the current BLS file, read for the years {}; published annual averages are not revised",
                    span.describe()
                ),
            },
            checksum: None,
        };
        let parsed = if self.mode() == NetworkMode::Offline && self.cached(&spec).is_none() {
            self.add_notice(
                "bls-cpi-u",
                Severity::Info,
                "Offline with no cached BLS CPI-U file: CPI-U values come from the app's built-in table \
                 (BLS series CUUR0000SA0 annual averages, 2000 to 2025, read from the BLS file on 2026-11-15)."
                    .into(),
            );
            None
        } else {
            match self.ensure_files(std::slice::from_ref(&spec)) {
                Ok(f) => {
                    let text = std::fs::read_to_string(&f[0].path)
                        .map_err(|e| DataError::io(&f[0].path, &e))?;
                    Some(parse_bls_series(&text, &spec.file_name, CPI_U_SERIES)?)
                }
                Err(DataError::Cancelled) => return Err(DataError::Cancelled),
                Err(e) => {
                    self.add_notice(
                        "bls-cpi-u",
                        Severity::Warning,
                        format!(
                            "The BLS CPI-U file could not be read ({e}). CPI-U values come from the app's built-in \
                             table (BLS series CUUR0000SA0 annual averages, 2000 to 2025, read on 2026-11-15)."
                        ),
                    );
                    None
                }
            }
        };
        let mut out = BTreeMap::new();
        for &y in years {
            let v = match &parsed {
                Some(p) => year_value(p, y).or_else(|| builtin(y)),
                None => builtin(y),
            };
            let Some(v) = v else {
                return Err(DataError::Invalid(format!(
                    "the CPI-U value for {y} is not available: BLS has published no month of {y}{}",
                    if parsed.is_none() {
                        " and the built-in table covers 2000 to 2025 only"
                    } else {
                        ""
                    }
                )));
            };
            if let CpiBasis::MeanOfMonths { months } = v.basis {
                self.add_notice(
                    "bls-cpi-u",
                    Severity::Warning,
                    format!(
                        "BLS has not yet published the {y} annual average CPI-U. The value used, {:.3}, is the \
                         mean of the {months} monthly values published so far; it will change slightly when BLS \
                         publishes the annual average.",
                        v.value
                    ),
                );
            }
            out.insert(y, v);
        }
        let source = match &parsed {
            Some(_) => format!(
                "BLS series {CPI_U_SERIES} (CPI-U, U.S. city average, all items, not seasonally adjusted, \
                 1982-84=100), from {BLS_CU_ALL_ITEMS_URL}"
            ),
            None => format!(
                "the app's built-in table of BLS series {CPI_U_SERIES} annual averages, read from \
                 {BLS_CU_ALL_ITEMS_URL} on 2026-11-15"
            ),
        };
        Ok(CpiU {
            series_id: CPI_U_SERIES.into(),
            years: out,
            source,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "series_id        \tyear\tperiod\t       value\tfootnote_codes\r\n\
        CUSR0000SA0      \t2000\tM01\t       168.8\t\r\n\
        CUUR0000SA0      \t2000\tM01\t       168.8\t\r\n\
        CUUR0000SA0      \t2000\tM13\t       172.2\t\r\n\
        CUUR0000SA0      \t2025\tM09\t     324.800\t\r\n\
        CUUR0000SA0      \t2025\tM10\t           -\tX\r\n\
        CUUR0000SA0      \t2026\tM01\t     325.252\t\r\n\
        CUUR0000SA0      \t2026\tM02\t     326.785\t\r\n\
        CUUR0000SA0      \t2026\tS01\t     326.000\t\r\n";

    #[test]
    fn reads_annual_averages_and_months() {
        let d = parse_bls_series(TEXT, "t", CPI_U_SERIES).unwrap();
        assert_eq!(d[&2000].annual, Some(172.2));
        assert_eq!(d[&2000].months.len(), 1);
        // The missing October 2025 is skipped, not read as zero.
        assert_eq!(d[&2025].months.len(), 1);
        let y = year_value(&d, 2000).unwrap();
        assert_eq!(y.value, 172.2);
        assert_eq!(y.basis, CpiBasis::PublishedAnnualAverage);
        // Not yet published: the mean of January and February, rounded.
        let y = year_value(&d, 2026).unwrap();
        assert_eq!(y.value, 326.019); // (325.252 + 326.785) / 2 = 326.0185
        assert_eq!(y.basis, CpiBasis::MeanOfMonths { months: 2 });
        assert!(year_value(&d, 1999).is_none());
    }

    #[test]
    fn rejects_other_layouts() {
        assert!(parse_bls_series("a\tb\n", "t", CPI_U_SERIES).is_err());
        assert!(
            parse_bls_series(
                "series_id\tyear\tperiod\tvalue\nX\t2000\tM01\t1\n",
                "t",
                CPI_U_SERIES
            )
            .is_err()
        );
    }

    #[test]
    fn factor_and_builtin_table() {
        let mut years = BTreeMap::new();
        for y in [2000, 2024] {
            years.insert(y, builtin(y).unwrap());
        }
        let c = CpiU {
            series_id: CPI_U_SERIES.into(),
            years,
            source: "test".into(),
        };
        let f = c.factor(2024, 2000).unwrap();
        assert!((f - 172.2 / 313.689).abs() < 1e-15);
        // Built-in years are consecutive and increasing in year.
        assert!(BUILTIN_CPI_U.windows(2).all(|w| w[1].0 == w[0].0 + 1));
        assert!(builtin(1999).is_none());
    }

    /// A guard against a slip in the built-in table that runs offline:
    /// annual averages (period M13) of series CUUR0000SA0, read again from
    /// the BLS file `cu.data.1.AllItems` on 2026-11-15 (Last-Modified
    /// 2026-11-10). The live test in `tm-synth` compares every year with the
    /// file itself, but only when someone runs it.
    #[test]
    fn builtin_table_matches_values_read_from_bls() {
        let v = |y: u16| builtin(y).unwrap().value;
        assert_eq!(v(2000), 172.2);
        assert_eq!(v(2006), 201.6);
        assert_eq!(v(2010), 218.056);
        assert_eq!(v(2019), 255.657);
        assert_eq!(v(2021), 270.970);
        assert_eq!(v(2024), 313.689);
        assert_eq!(v(2025), 321.943);
        // One 2024 dollar in year-2000 dollars, the factor the MTC model
        // pack needs with the 2020 to 2024 ACS.
        assert!((v(2000) / v(2024) - 0.54895).abs() < 1e-5);
        // Annual averages rise every year except 2009.
        for w in BUILTIN_CPI_U.windows(2) {
            assert!(w[1].1 > w[0].1 || w[1].0 == 2009, "{w:?}");
        }
    }
}

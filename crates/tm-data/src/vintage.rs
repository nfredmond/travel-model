//! Vintages (data years) and the directory-listing parsing used to discover
//! the latest one.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// A data year or an inclusive year range (ACS 5-year estimates span five).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Vintage {
    pub first_year: u16,
    pub last_year: u16,
}

impl Vintage {
    pub fn year(y: u16) -> Self {
        Self {
            first_year: y,
            last_year: y,
        }
    }

    pub fn span(first: u16, last: u16) -> Self {
        Self {
            first_year: first,
            last_year: last,
        }
    }

    /// Machine label used in cache paths and the ledger: `2024` or `2020-2024`.
    pub fn label(&self) -> String {
        if self.first_year == self.last_year {
            self.last_year.to_string()
        } else {
            format!("{}-{}", self.first_year, self.last_year)
        }
    }

    /// Plain-language label: `2024` or `2020 to 2024`.
    pub fn describe(&self) -> String {
        if self.first_year == self.last_year {
            self.last_year.to_string()
        } else {
            format!("{} to {}", self.first_year, self.last_year)
        }
    }
}

impl fmt::Display for Vintage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// Which year to fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum YearChoice {
    /// The newest year the publisher lists.
    #[default]
    Latest,
    /// A specific year chosen by the caller (the release year; for ACS
    /// 5-year data, the last year of the span).
    Year(u16),
}

/// The year chosen and how it was chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VintageChoice {
    pub year: u16,
    /// Plain-language account of how the year was determined.
    pub method: String,
}

/// The targets of `href` attributes in an HTML page, in page order. Absolute
/// links, query links (`?C=N;O=D`), and parent links are dropped.
pub fn hrefs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("href=") {
        let start = from + i + 5;
        from = start;
        let rest = &html[start..];
        let (val, used) = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => match rest[1..].find(q) {
                Some(end) => (&rest[1..1 + end], end + 2),
                None => continue,
            },
            Some(_) => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(rest.len());
                (&rest[..end], end)
            }
            None => break,
        };
        from = start + used;
        if val.is_empty()
            || val.starts_with('?')
            || val.starts_with('/')
            || val.starts_with('#')
            || val.contains("://")
            || val.starts_with("mailto:")
            || val.starts_with("..")
        {
            continue;
        }
        out.push(val.to_string());
    }
    out
}

/// Years in names of the form `<prefix><4 digits><suffix>`.
pub fn years_matching(names: &[String], prefix: &str, suffix: &str) -> BTreeSet<u16> {
    names
        .iter()
        .filter_map(|n| {
            let mid = n.strip_prefix(prefix)?.strip_suffix(suffix)?;
            if mid.len() == 4 && mid.bytes().all(|b| b.is_ascii_digit()) {
                mid.parse().ok()
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const APACHE: &str = r#"<html><body><table>
<tr><th><a href="?C=N;O=D">Name</a></th></tr>
<tr><td><a href="/geo/">Parent Directory</a></td></tr>
<tr><td><a href="TIGER2024/">TIGER2024/</a></td></tr>
<tr><td><a href="TIGER2025/">TIGER2025/</a></td></tr>
<tr><td><a href='TIGER2026/'>TIGER2026/</a></td></tr>
<tr><td><a href=TIGER_RD18/>x</a></td></tr>
<tr><td><a href="https://www.census.gov/">census</a></td></tr>
<link rel="stylesheet" HREF="style.css">
</table></body></html>"#;

    #[test]
    fn parses_listing_links() {
        let h = hrefs(APACHE);
        assert_eq!(
            h,
            vec![
                "TIGER2024/",
                "TIGER2025/",
                "TIGER2026/",
                "TIGER_RD18/",
                "style.css"
            ]
        );
        let years = years_matching(&h, "TIGER", "/");
        assert_eq!(
            years.into_iter().collect::<Vec<_>>(),
            vec![2024, 2025, 2026]
        );
    }

    #[test]
    fn year_pattern_is_strict() {
        let names: Vec<String> = [
            "vt_wac_S000_JT00_2023.csv.gz",
            "vt_wac_S000_JT00_2024.csv.gz",
            "vt_wac_S000_JT00_20245.csv.gz",
            "vt_wac_S000_JT01_2025.csv.gz",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let y = years_matching(&names, "vt_wac_S000_JT00_", ".csv.gz");
        assert_eq!(y.into_iter().collect::<Vec<_>>(), vec![2023, 2024]);
    }

    #[test]
    fn vintage_labels() {
        assert_eq!(Vintage::year(2026).label(), "2026");
        assert_eq!(Vintage::span(2020, 2024).label(), "2020-2024");
        assert_eq!(Vintage::span(2020, 2024).describe(), "2020 to 2024");
    }
}

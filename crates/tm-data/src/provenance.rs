//! The provenance ledger: one record per dataset file fetched or re-used,
//! plus notices about gaps and fallbacks. It serializes to JSON and travels
//! with a region's data. Records and notices are kept sorted, so the JSON is
//! the same for the same inputs.

use serde::{Deserialize, Serialize};

use crate::cache::Cache;
use crate::error::{DataError, Result};
use crate::sha256;

/// Publisher name used for every Census Bureau source.
pub const CENSUS_PUBLISHER: &str = "U.S. Census Bureau";

/// Terms for Census Bureau products.
pub const CENSUS_TERMS: &str = "Public domain in the United States: a work of the U.S. Government, \
     not subject to copyright (17 U.S.C. 105). No license is required; the Census Bureau asks \
     users to cite it as the source.";

/// The notice the Census Data API Terms of Service require applications to show.
pub const CENSUS_API_NOTICE: &str = "This product uses the Census Bureau Data API but is not endorsed or certified by the Census Bureau.";

/// Whether a file was downloaded in this session or re-used from the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheStatus {
    Downloaded,
    Reused,
    /// Built by this crate from downloaded bytes (an extract of a larger file).
    Extracted,
}

/// A checksum the publisher posts beside the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherChecksum {
    pub algorithm: String,
    pub expected: String,
    /// What the checksum covers, in plain language.
    pub covers: String,
    pub checksum_url: String,
    pub verified: bool,
}

/// For a file built from byte ranges of a larger published file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractSource {
    /// The published file the bytes came from.
    pub source_url: String,
    /// Its size on the server when the ranges were read.
    pub source_size_bytes: u64,
    pub source_last_modified: Option<String>,
    /// Byte ranges read, `[start, end]` inclusive, in file order.
    pub byte_ranges: Vec<[u64; 2]>,
    /// How the extract was made, in plain language.
    pub method: String,
}

/// One dataset file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceRecord {
    /// Stable identifier, for example `lodes8-wac-vt-S000-JT00`.
    pub dataset_id: String,
    pub title: String,
    pub publisher: String,
    /// Where the file came from. Any API key is replaced with `REDACTED`.
    pub source_url: String,
    /// Data year or year range, for example `2024` or `2020-2024`.
    pub vintage: String,
    /// How the vintage was chosen, in plain language.
    pub vintage_method: String,
    /// When the bytes were retrieved from the publisher (UTC).
    pub retrieved_utc: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub license: String,
    /// Text to display wherever the data is shown.
    pub attribution: String,
    /// Path inside the cache, with forward slashes.
    pub cache_path: String,
    pub cache_status: CacheStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_checksum: Option<PublisherChecksum>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_of: Option<ExtractSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// How serious a notice is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
}

/// Something the app must show the user: a gap, a fallback, a limit.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Notice {
    pub dataset_id: String,
    pub severity: Severity,
    pub message: String,
}

/// The ledger for one region's data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    pub records: Vec<ProvenanceRecord>,
    pub notices: Vec<Notice>,
}

/// Result of re-hashing one cached file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyResult {
    pub cache_path: String,
    pub recorded_sha256: String,
    pub actual_sha256: Option<String>,
    pub ok: bool,
}

impl Ledger {
    /// Adds a record, replacing an earlier one for the same cached file.
    pub fn add_record(&mut self, rec: ProvenanceRecord) {
        let key = |r: &ProvenanceRecord| {
            (
                r.dataset_id.clone(),
                r.vintage.clone(),
                r.cache_path.clone(),
            )
        };
        let k = key(&rec);
        match self.records.binary_search_by(|r| key(r).cmp(&k)) {
            Ok(i) => self.records[i] = rec,
            Err(i) => self.records.insert(i, rec),
        }
    }

    /// Adds a notice once.
    pub fn add_notice(&mut self, n: Notice) {
        if let Err(i) = self.notices.binary_search(&n) {
            self.notices.insert(i, n);
        }
    }

    /// Merges another ledger into this one.
    pub fn merge(&mut self, other: Ledger) {
        for r in other.records {
            self.add_record(r);
        }
        for n in other.notices {
            self.add_notice(n);
        }
    }

    /// Records whose dataset ID starts with a prefix.
    pub fn records_for<'a>(
        &'a self,
        prefix: &'a str,
    ) -> impl Iterator<Item = &'a ProvenanceRecord> + 'a {
        self.records
            .iter()
            .filter(move |r| r.dataset_id.starts_with(prefix))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("ledger serializes")
    }

    pub fn from_json(text: &str) -> Result<Self> {
        serde_json::from_str(text)
            .map_err(|e| DataError::parse("provenance ledger JSON", e.to_string()))
    }

    /// Re-hashes every cached file the ledger names.
    pub fn verify(&self, cache: &Cache) -> Vec<VerifyResult> {
        self.records
            .iter()
            .map(|r| {
                let path = cache.root().join(&r.cache_path);
                let actual = sha256::sha256_file(&path).ok().map(|(h, _)| h);
                VerifyResult {
                    cache_path: r.cache_path.clone(),
                    recorded_sha256: r.sha256.clone(),
                    ok: actual.as_deref() == Some(r.sha256.as_str()),
                    actual_sha256: actual,
                }
            })
            .collect()
    }
}

/// Descriptive fields shared by every file of one dataset request.
#[derive(Clone, Debug)]
pub(crate) struct DatasetMeta {
    pub title: String,
    pub publisher: String,
    pub license: String,
    pub attribution: String,
    pub vintage: String,
    pub vintage_method: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str, path: &str) -> ProvenanceRecord {
        ProvenanceRecord {
            dataset_id: id.into(),
            title: "t".into(),
            publisher: CENSUS_PUBLISHER.into(),
            source_url: "https://x.test/f".into(),
            vintage: "2024".into(),
            vintage_method: "m".into(),
            retrieved_utc: "2026-11-14T00:00:00Z".into(),
            size_bytes: 3,
            sha256: sha256::sha256_hex(b"abc"),
            license: CENSUS_TERMS.into(),
            attribution: "a".into(),
            cache_path: path.into(),
            cache_status: CacheStatus::Downloaded,
            publisher_checksum: None,
            extract_of: None,
            notes: vec![],
        }
    }

    #[test]
    fn records_sorted_and_replaced() {
        let mut l = Ledger::default();
        l.add_record(rec("b", "b/1"));
        l.add_record(rec("a", "a/1"));
        let mut again = rec("b", "b/1");
        again.cache_status = CacheStatus::Reused;
        l.add_record(again);
        assert_eq!(l.records.len(), 2);
        assert_eq!(l.records[0].dataset_id, "a");
        assert_eq!(l.records[1].cache_status, CacheStatus::Reused);
        l.add_notice(Notice {
            dataset_id: "z".into(),
            severity: Severity::Warning,
            message: "m".into(),
        });
        l.add_notice(Notice {
            dataset_id: "z".into(),
            severity: Severity::Warning,
            message: "m".into(),
        });
        assert_eq!(l.notices.len(), 1);
    }

    #[test]
    fn json_round_trip_is_stable() {
        let mut l = Ledger::default();
        l.add_record(rec("x", "x/1"));
        let j = l.to_json();
        assert!(j.contains("\"cache_status\": \"downloaded\""));
        assert!(!j.contains("extract_of"));
        let back = Ledger::from_json(&j).unwrap();
        assert_eq!(back, l);
        assert_eq!(back.to_json(), j);
    }

    #[test]
    fn verify_detects_changed_file() {
        let dir = std::env::temp_dir().join(format!("tm-data-ledger-{}", std::process::id()));
        let cache = Cache::new(&dir).unwrap();
        std::fs::create_dir_all(dir.join("x")).unwrap();
        std::fs::write(dir.join("x/1"), b"abc").unwrap();
        let mut l = Ledger::default();
        l.add_record(rec("x", "x/1"));
        assert!(l.verify(&cache)[0].ok);
        std::fs::write(dir.join("x/1"), b"abd").unwrap();
        assert!(!l.verify(&cache)[0].ok);
        std::fs::remove_dir_all(&dir).ok();
    }
}

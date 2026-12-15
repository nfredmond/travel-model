//! Snapshots: cached copies of files that the publisher replaces under the
//! same URL (a daily OpenStreetMap extract, a transit agency's latest GTFS
//! feed), and catalogs read as index files but recorded in the ledger.
//!
//! A snapshot lives at `<root>/<dataset id>/<stamp>/<file name>` with the
//! usual provenance sidecar. The stamp is known only after the download (the
//! extract's own data timestamp, or the retrieval time), so a download lands
//! in `<root>/<dataset id>/_incoming/` first and is moved into place once its
//! stamp is known.

use std::path::{Path, PathBuf};

use crate::cache::Cache;
use crate::error::{DataError, Result};
use crate::fetch::{DownloadInfo, Expect};
use crate::provenance::{CacheStatus, ProvenanceRecord, PublisherChecksum};
use crate::session::{CachedFile, DataSession, IndexText};
use crate::sha256;
use crate::utc;

/// What the ledger says about a snapshot file.
#[derive(Clone, Debug)]
pub(crate) struct SnapshotMeta {
    pub title: String,
    pub publisher: String,
    pub license: String,
    pub attribution: String,
    pub vintage: String,
    pub vintage_method: String,
}

/// A path-safe stamp from an RFC 3339 UTC time: `2026-11-13T212220Z`.
pub(crate) fn stamp_of(rfc3339: &str) -> String {
    rfc3339.replace(':', "")
}

impl DataSession {
    /// Cached snapshots of a dataset whose file name ends with `suffix`,
    /// newest stamp first. Files whose sidecar is missing, whose size does not
    /// match, or (when re-hashing is on) whose SHA-256 does not match are
    /// skipped and listed in the second return value.
    pub(crate) fn snapshots(
        &self,
        dataset_id: &str,
        suffix: &str,
    ) -> (Vec<CachedFile>, Vec<String>) {
        let dir = self.cache().root().join(dataset_id);
        let mut stamps: Vec<String> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('_'))
                .collect(),
            Err(_) => Vec::new(),
        };
        stamps.sort();
        stamps.reverse();
        let mut good = Vec::new();
        let mut bad = Vec::new();
        for st in stamps {
            let sd = dir.join(&st);
            let mut names: Vec<PathBuf> = match std::fs::read_dir(&sd) {
                Ok(rd) => rd
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .map(|n| n.to_string_lossy().ends_with(suffix))
                            .unwrap_or(false)
                    })
                    .collect(),
                Err(_) => continue,
            };
            names.sort();
            for path in names {
                match self.check_snapshot(&path) {
                    Ok(rec) => good.push(CachedFile { path, record: rec }),
                    Err(why) => bad.push(format!("{}: {why}", self.cache().relative(&path))),
                }
            }
        }
        (good, bad)
    }

    fn check_snapshot(&self, path: &Path) -> std::result::Result<ProvenanceRecord, String> {
        let side = Cache::load_sidecar(path)
            .ok_or_else(|| "the cached file has no provenance record beside it".to_string())?;
        let len = std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| e.to_string())?;
        if len != side.size_bytes {
            return Err(format!(
                "the cached file is {len} bytes but its record says {}",
                side.size_bytes
            ));
        }
        if self.verify_on_reuse() {
            let (h, _) = sha256::sha256_file(path).map_err(|e| e.to_string())?;
            if h != side.sha256 {
                return Err("the cached file no longer matches its recorded SHA-256".into());
            }
        }
        let mut rec = side;
        rec.cache_path = self.cache().relative(path);
        Ok(rec)
    }

    /// Adds a cached snapshot to the ledger as re-used.
    pub(crate) fn reuse_snapshot(&mut self, mut cf: CachedFile) -> CachedFile {
        cf.record.cache_status = CacheStatus::Reused;
        self.add_record(cf.record.clone());
        cf
    }

    /// Where a snapshot download lands before its stamp is known.
    pub(crate) fn incoming_path(&self, dataset_id: &str, file_name: &str) -> Result<PathBuf> {
        self.cache().path_for(dataset_id, "_incoming", file_name)
    }

    /// Moves a downloaded file into `<dataset>/<stamp>/<file name>`, writes
    /// its sidecar, and adds it to the ledger.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_snapshot(
        &mut self,
        incoming: &Path,
        info: &DownloadInfo,
        dataset_id: &str,
        stamp: &str,
        file_name: &str,
        source_url: &str,
        meta: SnapshotMeta,
        checksum: Option<PublisherChecksum>,
        mut notes: Vec<String>,
    ) -> Result<CachedFile> {
        let dest = self.cache().path_for(dataset_id, stamp, file_name)?;
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(|e| DataError::io(dir, &e))?;
        }
        std::fs::rename(incoming, &dest).map_err(|e| DataError::io(&dest, &e))?;
        self.fetcher.note_file_downloaded();
        if info.resumed {
            notes.push("the transfer was interrupted and resumed with a range request".into());
        }
        if info.final_url != source_url {
            notes.push(format!("served from {} after a redirect", info.final_url));
        }
        if let Some(lm) = &info.last_modified {
            notes.push(format!("server Last-Modified: {lm}"));
        }
        let retrieved = utc::now_rfc3339();
        let rec = ProvenanceRecord {
            dataset_id: dataset_id.to_string(),
            title: meta.title,
            publisher: meta.publisher,
            source_url: source_url.to_string(),
            vintage: meta.vintage,
            vintage_method: meta.vintage_method,
            attribution: meta
                .attribution
                .replace("{accessed}", &utc::citation_date(&retrieved)),
            retrieved_utc: retrieved,
            size_bytes: info.size,
            sha256: info.sha256.clone(),
            license: meta.license,
            cache_path: self.cache().relative(&dest),
            cache_status: CacheStatus::Downloaded,
            publisher_checksum: checksum,
            extract_of: None,
            notes,
        };
        Cache::save_sidecar(&dest, &rec)?;
        self.add_record(rec.clone());
        Ok(CachedFile {
            path: dest,
            record: rec,
        })
    }

    /// A catalog read as an index file (cached for the session's index age,
    /// any age offline) and recorded in the ledger, because the app shows
    /// where its list of extracts or feeds came from and under what terms.
    pub(crate) fn catalog_text(
        &mut self,
        url: &str,
        what: &str,
        expect: Expect,
        dataset_id: &str,
        meta: SnapshotMeta,
    ) -> Result<IndexText> {
        let before = self.stats().requests;
        let text = self.index_text(url, what, expect)?;
        let fetched = self.stats().requests > before;
        let path = self.cache().index_path(url);
        let rec = ProvenanceRecord {
            dataset_id: dataset_id.to_string(),
            title: meta.title,
            publisher: meta.publisher,
            source_url: url.to_string(),
            vintage: if meta.vintage.is_empty() {
                text.retrieved_utc.clone()
            } else {
                meta.vintage
            },
            vintage_method: meta.vintage_method,
            attribution: meta
                .attribution
                .replace("{accessed}", &utc::citation_date(&text.retrieved_utc)),
            retrieved_utc: text.retrieved_utc.clone(),
            size_bytes: text.text.len() as u64,
            sha256: sha256::sha256_hex(text.text.as_bytes()),
            license: meta.license,
            cache_path: self.cache().relative(&path),
            cache_status: if fetched {
                CacheStatus::Downloaded
            } else {
                CacheStatus::Reused
            },
            publisher_checksum: None,
            extract_of: None,
            notes: Vec::new(),
        };
        self.add_record(rec);
        Ok(text)
    }
}

/// Age in days of an RFC 3339 time, rounded down, or `None` if unparsable.
pub(crate) fn age_days(rfc3339: &str) -> Option<i64> {
    let t = utc::parse_rfc3339(rfc3339)?;
    Some((utc::unix_now() - t).div_euclid(86_400))
}

/// Age in seconds of an RFC 3339 time.
pub(crate) fn age_secs(rfc3339: &str) -> Option<i64> {
    Some(utc::unix_now() - utc::parse_rfc3339(rfc3339)?)
}

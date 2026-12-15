//! A data session: one fetcher, one cache, one provenance ledger. Each source
//! module adds methods to [`DataSession`] that fetch (or re-use) files and
//! return typed results.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cache::{Cache, IndexMeta, NetworkMode, write_atomic};
use crate::error::{DataError, MissingItem, Result};
use crate::fetch::{CancelFlag, Expect, FetchStats, Fetcher, ProgressCallback, RetryPolicy};
use crate::http::{HttpConfig, Transport, UreqTransport};
use crate::provenance::{
    CacheStatus, DatasetMeta, ExtractSource, Ledger, Notice, ProvenanceRecord, PublisherChecksum,
    Severity,
};
use crate::secret::ApiKey;
use crate::sha256;
use crate::utc;
use crate::vintage::{VintageChoice, YearChoice, hrefs, years_matching};

/// Settings for a session.
#[derive(Clone, Debug)]
pub struct SessionOptions {
    /// Cache directory, supplied by the caller.
    pub cache_root: PathBuf,
    pub mode: NetworkMode,
    /// How long a cached directory listing counts as current in online mode.
    /// Offline mode uses cached listings of any age.
    pub index_max_age: Duration,
    /// Re-hash cached files before re-using them.
    pub verify_on_reuse: bool,
    pub retry: RetryPolicy,
    pub http: HttpConfig,
}

impl SessionOptions {
    pub fn new(cache_root: impl Into<PathBuf>) -> Self {
        Self {
            cache_root: cache_root.into(),
            mode: NetworkMode::Online,
            index_max_age: Duration::from_secs(24 * 3600),
            verify_on_reuse: true,
            retry: RetryPolicy::default(),
            http: HttpConfig::default(),
        }
    }
}

/// How a publisher checksum relates to the file.
#[derive(Clone, Debug)]
pub(crate) struct ChecksumSpec {
    /// URL of the `.sha256sum` file.
    pub url: String,
    /// The checksum covers the decompressed content of a `.gz` file.
    pub covers_gunzipped: bool,
}

/// One file to fetch or re-use.
#[derive(Clone, Debug)]
pub(crate) struct FileSpec {
    pub dataset_id: String,
    pub file_name: String,
    /// URL without any API key.
    pub url: String,
    pub with_key: bool,
    pub expect: Expect,
    pub label: String,
    pub meta: DatasetMeta,
    pub checksum: Option<ChecksumSpec>,
}

/// A file available in the cache, with its provenance record.
#[derive(Clone, Debug)]
pub(crate) struct CachedFile {
    pub path: PathBuf,
    pub record: ProvenanceRecord,
}

/// Text of an index file (directory listing or version file).
#[derive(Clone, Debug)]
pub(crate) struct IndexText {
    pub url: String,
    pub text: String,
    pub retrieved_utc: String,
}

impl IndexText {
    pub(crate) fn names(&self) -> Vec<String> {
        hrefs(&self.text)
    }
    pub(crate) fn describe(&self) -> String {
        format!("{} (listing retrieved {})", self.url, self.retrieved_utc)
    }
}

/// One fetcher, one cache, one ledger.
pub struct DataSession {
    pub(crate) fetcher: Fetcher,
    pub(crate) cache: Cache,
    mode: NetworkMode,
    index_max_age: Duration,
    verify_on_reuse: bool,
    ledger: Ledger,
}

impl DataSession {
    /// A session using the real HTTP client.
    pub fn new(opts: SessionOptions) -> Result<Self> {
        let t = UreqTransport::new(&opts.http);
        Self::with_transport(opts, Box::new(t))
    }

    /// A session with a supplied transport (tests use a scripted one).
    pub fn with_transport(opts: SessionOptions, transport: Box<dyn Transport>) -> Result<Self> {
        Ok(Self {
            fetcher: Fetcher::new(transport, opts.retry.clone()),
            cache: Cache::new(&opts.cache_root)?,
            mode: opts.mode,
            index_max_age: opts.index_max_age,
            verify_on_reuse: opts.verify_on_reuse,
            ledger: Ledger::default(),
        })
    }

    /// A worker for an independent group of public inputs. Only the
    /// gatherer can split work, after separating every cache writer.
    pub(crate) fn public_source(&self, slot: usize) -> Self {
        Self {
            fetcher: self.fetcher.public_source(slot),
            cache: self.cache.clone(),
            mode: self.mode,
            index_max_age: self.index_max_age,
            verify_on_reuse: self.verify_on_reuse,
            ledger: Ledger::default(),
        }
    }

    pub fn mode(&self) -> NetworkMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: NetworkMode) {
        self.mode = mode;
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    /// The fetcher, for setting a progress callback, a sleep function, or a
    /// shared cancel flag.
    pub fn fetcher_mut(&mut self) -> &mut Fetcher {
        &mut self.fetcher
    }

    pub fn set_progress(&mut self, cb: Option<ProgressCallback>) {
        self.fetcher.set_progress(cb);
    }

    pub fn cancel_flag(&self) -> CancelFlag {
        self.fetcher.cancel_flag()
    }

    /// Supplies (or removes) a Census API key. Only the API path uses it.
    pub fn set_api_key(&mut self, key: Option<ApiKey>) {
        self.fetcher.set_api_key(key);
    }

    pub fn has_api_key(&self) -> bool {
        self.fetcher.has_api_key()
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Takes the ledger, leaving an empty one.
    pub fn take_ledger(&mut self) -> Ledger {
        std::mem::take(&mut self.ledger)
    }

    pub fn stats(&self) -> FetchStats {
        self.fetcher.stats()
    }

    /// Whether cached files are re-hashed before re-use.
    pub(crate) fn verify_on_reuse(&self) -> bool {
        self.verify_on_reuse
    }

    /// Adds a provenance record built by a source module.
    pub(crate) fn add_record(&mut self, rec: ProvenanceRecord) {
        self.ledger.add_record(rec);
    }

    pub(crate) fn add_notice(&mut self, dataset_id: &str, severity: Severity, message: String) {
        self.ledger.add_notice(Notice {
            dataset_id: dataset_id.to_string(),
            severity,
            message,
        });
    }

    fn vintage_dir(spec: &FileSpec) -> &str {
        &spec.meta.vintage
    }

    pub(crate) fn path_of(&self, spec: &FileSpec) -> Result<PathBuf> {
        self.cache
            .path_for(&spec.dataset_id, Self::vintage_dir(spec), &spec.file_name)
    }

    fn missing(&self, spec: &FileSpec, path: &Path, reason: Option<String>) -> MissingItem {
        MissingItem {
            what: format!("{} ({})", spec.meta.title, spec.file_name),
            url: self.fetcher.redact(&spec.url),
            cache_path: self.cache.relative(path),
            reason,
        }
    }

    /// The cached copy of a file, checked against its sidecar.
    /// `Ok(None)`: not cached. `Err(reason)`: cached but not usable.
    fn try_reuse(
        &self,
        spec: &FileSpec,
        path: &Path,
    ) -> std::result::Result<Option<CachedFile>, String> {
        if !path.exists() {
            return Ok(None);
        }
        let Some(side) = Cache::load_sidecar(path) else {
            return Err("the cached file has no provenance record beside it".into());
        };
        if side.source_url != self.fetcher.redact(&spec.url) {
            return Err(
                "the cached file's source URL differs from the requested source URL".into(),
            );
        }
        let len = std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| e.to_string())?;
        if len != side.size_bytes {
            return Err(format!(
                "the cached file is {len} bytes but its record says {}",
                side.size_bytes
            ));
        }
        if self.verify_on_reuse {
            let (h, _) = sha256::sha256_file(path).map_err(|e| e.to_string())?;
            if h != side.sha256 {
                return Err("the cached file no longer matches its recorded SHA-256".into());
            }
        }
        let mut rec = side;
        rec.title = spec.meta.title.clone();
        rec.publisher = spec.meta.publisher.clone();
        rec.license = spec.meta.license.clone();
        rec.attribution = fill_accessed(&spec.meta.attribution, &rec.retrieved_utc);
        rec.vintage = spec.meta.vintage.clone();
        rec.vintage_method = spec.meta.vintage_method.clone();
        rec.cache_path = self.cache.relative(path);
        if rec.cache_status != CacheStatus::Extracted {
            rec.cache_status = CacheStatus::Reused;
        }
        Ok(Some(CachedFile {
            path: path.to_path_buf(),
            record: rec,
        }))
    }

    /// A cached file if present and usable, without touching the network and
    /// without adding to the ledger.
    pub(crate) fn cached(&self, spec: &FileSpec) -> Option<CachedFile> {
        let path = self.path_of(spec).ok()?;
        self.try_reuse(spec, &path).ok().flatten()
    }

    /// Makes every file available, downloading what is missing (online) or
    /// reporting all missing files at once (offline). Adds each to the ledger.
    pub(crate) fn ensure_files(&mut self, specs: &[FileSpec]) -> Result<Vec<CachedFile>> {
        let mut slots: Vec<Option<CachedFile>> = Vec::with_capacity(specs.len());
        let mut missing = Vec::new();
        for spec in specs {
            let path = self.path_of(spec)?;
            match self.try_reuse(spec, &path) {
                Ok(Some(cf)) => slots.push(Some(cf)),
                Ok(None) => {
                    if self.mode == NetworkMode::Offline {
                        missing.push(self.missing(spec, &path, None));
                    }
                    slots.push(None);
                }
                Err(reason) => {
                    if self.mode == NetworkMode::Offline {
                        missing.push(self.missing(spec, &path, Some(reason)));
                    }
                    slots.push(None);
                }
            }
        }
        if !missing.is_empty() {
            return Err(DataError::MissingFromCache { items: missing });
        }
        let mut out = Vec::with_capacity(specs.len());
        for (spec, slot) in specs.iter().zip(slots) {
            let cf = match slot {
                Some(cf) => cf,
                None => self.download(spec)?,
            };
            self.ledger.add_record(cf.record.clone());
            out.push(cf);
        }
        Ok(out)
    }

    fn download(&mut self, spec: &FileSpec) -> Result<CachedFile> {
        let path = self.path_of(spec)?;
        let mut tries = 0;
        loop {
            tries += 1;
            let info = if spec.with_key {
                // Key-bearing requests keep their URL out of resume state.
                self.fetcher
                    .download_to_file(&spec.url, true, spec.expect, &spec.label, &path)?
            } else {
                // Public bulk files can be hundreds of megabytes. Keep the
                // validated prefix across cancellation or a process restart.
                self.fetcher
                    .download_resumable(&spec.url, spec.expect, &spec.label, &path)?
            };
            let mut checksum = None;
            if let Some(cs) = &spec.checksum {
                let expected = self.publisher_checksum(cs, &spec.file_name)?;
                let actual = if cs.covers_gunzipped {
                    let f = std::fs::File::open(&path).map_err(|e| DataError::io(&path, &e))?;
                    sha256::sha256_reader(flate2::read::GzDecoder::new(f))
                        .map_err(|e| DataError::io(&path, &e))?
                        .0
                } else {
                    info.sha256.clone()
                };
                if actual != expected {
                    let _ = std::fs::remove_file(&path);
                    if tries < 2 {
                        continue;
                    }
                    return Err(DataError::ChecksumMismatch {
                        url: self.fetcher.redact(&spec.url),
                        expected,
                        actual,
                    });
                }
                checksum = Some(PublisherChecksum {
                    algorithm: "SHA-256".into(),
                    expected,
                    covers: if cs.covers_gunzipped {
                        "the decompressed contents of the .gz file".into()
                    } else {
                        "the file as downloaded".into()
                    },
                    checksum_url: cs.url.clone(),
                    verified: true,
                });
            }
            self.fetcher.note_file_downloaded();
            let mut notes = Vec::new();
            if info.resumed {
                notes.push("the transfer was interrupted and resumed with a range request".into());
            }
            if let Some(lm) = &info.last_modified {
                notes.push(format!("server Last-Modified: {lm}"));
            }
            let retrieved = utc::now_rfc3339();
            let rec = ProvenanceRecord {
                dataset_id: spec.dataset_id.clone(),
                title: spec.meta.title.clone(),
                publisher: spec.meta.publisher.clone(),
                source_url: self.fetcher.redact(&spec.url),
                vintage: spec.meta.vintage.clone(),
                vintage_method: spec.meta.vintage_method.clone(),
                attribution: fill_accessed(&spec.meta.attribution, &retrieved),
                retrieved_utc: retrieved,
                size_bytes: info.size,
                sha256: info.sha256,
                license: spec.meta.license.clone(),
                cache_path: self.cache.relative(&path),
                cache_status: CacheStatus::Downloaded,
                publisher_checksum: checksum,
                extract_of: None,
                notes,
            };
            Cache::save_sidecar(&path, &rec)?;
            return Ok(CachedFile { path, record: rec });
        }
    }

    /// Fetches and parses a `sha256sum`-style file: `<hex>  <name>`.
    fn publisher_checksum(&mut self, cs: &ChecksumSpec, file_name: &str) -> Result<String> {
        let (bytes, _) =
            self.fetcher
                .get_bytes(&cs.url, false, Expect::Data, "checksum", 64 * 1024)?;
        let text = String::from_utf8_lossy(&bytes);
        let want_name = if cs.covers_gunzipped {
            file_name.strip_suffix(".gz").unwrap_or(file_name)
        } else {
            file_name
        };
        parse_sha256sum(&text, want_name).ok_or_else(|| {
            DataError::parse(
                self.fetcher.redact(&cs.url),
                format!("no SHA-256 line for {want_name}"),
            )
        })
    }

    /// Stores bytes this crate built (an extract) as a cached file with a
    /// provenance record, and adds it to the ledger.
    pub(crate) fn store_extract(
        &mut self,
        spec: &FileSpec,
        bytes: &[u8],
        extract: ExtractSource,
        notes: Vec<String>,
    ) -> Result<CachedFile> {
        let path = self.path_of(spec)?;
        write_atomic(&path, bytes)?;
        let retrieved = utc::now_rfc3339();
        let rec = ProvenanceRecord {
            dataset_id: spec.dataset_id.clone(),
            title: spec.meta.title.clone(),
            publisher: spec.meta.publisher.clone(),
            source_url: self.fetcher.redact(&spec.url),
            vintage: spec.meta.vintage.clone(),
            vintage_method: spec.meta.vintage_method.clone(),
            attribution: fill_accessed(&spec.meta.attribution, &retrieved),
            retrieved_utc: retrieved,
            size_bytes: bytes.len() as u64,
            sha256: sha256::sha256_hex(bytes),
            license: spec.meta.license.clone(),
            cache_path: self.cache.relative(&path),
            cache_status: CacheStatus::Extracted,
            publisher_checksum: None,
            extract_of: Some(extract),
            notes,
        };
        Cache::save_sidecar(&path, &rec)?;
        self.ledger.add_record(rec.clone());
        Ok(CachedFile { path, record: rec })
    }

    /// A directory listing or small index file. Online, a cached copy younger
    /// than `index_max_age` is used; offline, any cached copy is used.
    pub(crate) fn index_text(
        &mut self,
        url: &str,
        what: &str,
        expect: Expect,
    ) -> Result<IndexText> {
        let path = self.cache.index_path(url);
        let meta_path = Cache::index_meta_path(&path);
        let valid = |text: &str| {
            !text.trim().is_empty()
                && !text.as_bytes().contains(&0)
                && (expect != Expect::Json
                    || serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok())
        };
        let mut damaged = false;
        let mut cached = || -> Option<(String, IndexMeta)> {
            let text = std::fs::read_to_string(&path).ok()?;
            let meta: IndexMeta =
                serde_json::from_str(&std::fs::read_to_string(&meta_path).ok()?).ok()?;
            // URL punctuation is flattened in index paths. Distinct URLs can
            // share a path, so the metadata must name this exact request.
            if meta.url != url {
                return None;
            }
            if !valid(&text)
                || meta
                    .sha256
                    .as_ref()
                    .is_some_and(|h| *h != sha256::sha256_hex(text.as_bytes()))
            {
                damaged = true;
                return None;
            }
            Some((text, meta))
        };
        if let Some((text, meta)) = cached() {
            let age = utc::unix_now().saturating_sub(meta.retrieved_unix);
            let fresh = age >= 0 && (age as u64) < self.index_max_age.as_secs();
            if self.mode == NetworkMode::Offline || fresh {
                return Ok(IndexText {
                    url: url.to_string(),
                    text,
                    retrieved_utc: meta.retrieved_utc,
                });
            }
        }
        if self.mode == NetworkMode::Offline {
            return Err(DataError::MissingFromCache {
                items: vec![MissingItem {
                    what: what.to_string(),
                    url: url.to_string(),
                    cache_path: self.cache.relative(&path),
                    reason: damaged.then(|| {
                        "The saved index is damaged. Reconnect to download it again.".into()
                    }),
                }],
            });
        }
        let (bytes, _) = self
            .fetcher
            .get_bytes(url, false, expect, what, 8 * 1024 * 1024)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if !valid(&text) {
            return Err(DataError::Invalid(format!(
                "The server returned an empty or unreadable index for {what}. The saved copy was left in place."
            )));
        }
        let now = utc::unix_now();
        let meta = IndexMeta {
            url: url.to_string(),
            retrieved_utc: utc::format_rfc3339(now),
            retrieved_unix: now,
            sha256: Some(sha256::sha256_hex(text.as_bytes())),
        };
        write_atomic(&path, text.as_bytes())?;
        write_atomic(
            &meta_path,
            serde_json::to_string_pretty(&meta)
                .expect("meta serializes")
                .as_bytes(),
        )?;
        Ok(IndexText {
            url: url.to_string(),
            text,
            retrieved_utc: meta.retrieved_utc,
        })
    }

    /// Finds the newest year directory `<prefix><year><suffix>` under
    /// `root_url` for which `confirm` finds the needed file, or applies the
    /// caller's override. `confirm` returns a plain-language description of
    /// the evidence (for example the listing that holds the file).
    pub(crate) fn discover_year(
        &mut self,
        choice: YearChoice,
        what: &str,
        root_url: &str,
        prefix: &str,
        suffix: &str,
        mut confirm: impl FnMut(&mut Self, u16) -> Result<Option<String>>,
    ) -> Result<VintageChoice> {
        if let YearChoice::Year(y) = choice {
            return Ok(VintageChoice {
                year: y,
                method: format!("year {y} set by the caller (override); no listing was read"),
            });
        }
        let root = self.index_text(
            root_url,
            &format!("directory listing for {what}"),
            Expect::Html,
        )?;
        let years = years_matching(&root.names(), prefix, suffix);
        let newest = years.iter().next_back().copied();
        for &y in years.iter().rev() {
            if let Some(evidence) = confirm(self, y)? {
                let mut method = format!(
                    "newest year listed at {} that has {what}; {evidence}",
                    root.describe()
                );
                if Some(y) != newest {
                    let skipped: Vec<String> = years
                        .iter()
                        .filter(|&&x| x > y)
                        .map(|x| x.to_string())
                        .collect();
                    method.push_str(&format!(
                        "; newer year folder(s) {} do not yet have it",
                        skipped.join(", ")
                    ));
                }
                return Ok(VintageChoice { year: y, method });
            }
        }
        Err(DataError::VintageNotFound {
            what: what.to_string(),
            looked_in: root_url.to_string(),
        })
    }
}

/// Replaces `{accessed}` in attribution text with the retrieval date.
fn fill_accessed(attribution: &str, retrieved_utc: &str) -> String {
    attribution.replace("{accessed}", &utc::citation_date(retrieved_utc))
}

/// Finds the hash for `name` in `sha256sum` output. Accepts the binary-mode
/// marker (`*name`). A file with a single line and no name match is accepted
/// only if that line names no file.
pub(crate) fn parse_sha256sum(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), file) = (parts.next(), parts.next()) else {
            continue;
        };
        let hash = hash.to_ascii_lowercase();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        match file {
            Some(f) if f.trim_start_matches('*') == name => return Some(hash),
            None => return Some(hash),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fetch::tests::{Script, ok};

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "tm-data-{tag}-{}-{}",
            std::process::id(),
            utc::unix_now()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    pub(crate) fn session(script: &Script, root: &Path, mode: NetworkMode) -> DataSession {
        let mut opts = SessionOptions::new(root);
        opts.mode = mode;
        opts.retry.base_delay = Duration::from_millis(1);
        opts.retry.max_delay = Duration::from_millis(2);
        let mut s = DataSession::with_transport(opts, Box::new(script.clone())).unwrap();
        s.fetcher_mut().set_sleeper(Box::new(|_| {}));
        s
    }

    pub(crate) fn meta(v: &str) -> DatasetMeta {
        DatasetMeta {
            title: "Test file".into(),
            publisher: "Pub".into(),
            license: "terms".into(),
            attribution: "attrib".into(),
            vintage: v.into(),
            vintage_method: "set by test".into(),
        }
    }

    fn spec(name: &str) -> FileSpec {
        FileSpec {
            dataset_id: "test-ds".into(),
            file_name: name.into(),
            url: format!("https://h.test/{name}"),
            with_key: false,
            expect: Expect::Data,
            label: name.into(),
            meta: meta("2024"),
            checksum: None,
        }
    }

    #[test]
    fn public_downloads_resume_between_sessions() {
        let root = temp_dir("session-resume");
        let body = vec![42u8; 300_000];
        let saved = 262_144;
        let script = Script::new(vec![
            ok(
                200,
                vec![
                    ("content-length", body.len().to_string()),
                    ("accept-ranges", "bytes".into()),
                    ("etag", "\"v1\"".into()),
                ],
                &body,
            ),
            ok(
                206,
                vec![
                    ("content-range", format!("bytes {saved}-299999/300000")),
                    ("etag", "\"v1\"".into()),
                ],
                &body[saved..],
            ),
        ]);
        let sp = spec("bulk.csv");
        let mut first = session(&script, &root, NetworkMode::Online);
        let cancel = first.cancel_flag();
        first.set_progress(Some(Box::new(move |p| {
            if p.bytes_done >= saved as u64 {
                cancel.cancel();
            }
        })));
        assert!(matches!(
            first.ensure_files(std::slice::from_ref(&sp)),
            Err(DataError::Cancelled)
        ));
        assert!(!first.path_of(&sp).unwrap().exists());
        assert!(
            crate::fetch::suffixed(&first.path_of(&sp).unwrap(), ".partial.json").exists(),
            "cancelled public downloads keep resumable state"
        );
        let mut second = session(&script, &root, NetworkMode::Online);
        let files = second.ensure_files(&[sp]).unwrap();
        assert_eq!(script.requests()[1].range, Some((saved as u64, None)));
        assert_eq!(script.requests()[1].if_range.as_deref(), Some("\"v1\""));
        assert_eq!(std::fs::read(&files[0].path).unwrap(), body);
        assert_eq!(files[0].record.sha256, sha256::sha256_hex(&body));
        assert_eq!(second.stats().bytes_received, (body.len() - saved) as u64);
        assert_eq!(second.stats().files_downloaded, 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_revision_invalidates_a_cached_extract() {
        let root = temp_dir("source-revision");
        let mut original = spec("grades.csv");
        original.url = "https://h.test/membership-v1.zip".into();
        let script = Script::new(vec![ok(200, vec![], b"new")]);
        let mut s = session(&script, &root, NetworkMode::Online);
        s.store_extract(
            &original,
            b"old",
            ExtractSource {
                source_url: original.url.clone(),
                source_size_bytes: 100,
                source_last_modified: None,
                byte_ranges: vec![],
                method: "test extract".into(),
            },
            vec![],
        )
        .unwrap();
        let mut revised = original.clone();
        revised.url = "https://h.test/membership-v2.zip".into();
        assert!(s.cached(&original).is_some());
        assert!(
            s.cached(&revised).is_none(),
            "a revised source needs a new extract"
        );
        s.set_mode(NetworkMode::Offline);
        let e = s.ensure_files(std::slice::from_ref(&revised)).unwrap_err();
        assert!(e.to_string().contains("source URL"), "{e}");
        s.set_mode(NetworkMode::Online);
        let files = s.ensure_files(&[revised]).unwrap();
        assert_eq!(std::fs::read(&files[0].path).unwrap(), b"new");
        assert_eq!(script.requests().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn damaged_listing_is_reported_offline_and_replaced_online() {
        let root = temp_dir("index-damage");
        let url = "https://h.test/list.json";
        let script = Script::new(vec![
            ok(200, vec![], br#"{"year":2022}"#),
            ok(200, vec![], br#"{"year":2023}"#),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let read = |s: &mut DataSession| s.index_text(url, "test listing", Expect::Json);
        let path = s.cache.index_path(url);
        assert_eq!(read(&mut s).unwrap().text, r#"{"year":2022}"#);
        s.set_mode(NetworkMode::Offline);
        // The altered index is still valid JSON of the original length.
        std::fs::write(&path, br#"{"year":2025}"#).unwrap();
        let Err(DataError::MissingFromCache { items }) = read(&mut s) else {
            panic!("an altered listing must not be reused")
        };
        assert!(items[0].reason.as_deref().unwrap().contains("damaged"));
        assert_eq!(script.requests().len(), 1);
        s.set_mode(NetworkMode::Online);
        assert_eq!(read(&mut s).unwrap().text, r#"{"year":2023}"#);
        s.set_mode(NetworkMode::Offline);
        let meta_path = Cache::index_meta_path(&path);
        let mut meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
        meta.as_object_mut().unwrap().remove("sha256");
        std::fs::write(meta_path, meta.to_string()).unwrap();
        assert_eq!(read(&mut s).unwrap().text, r#"{"year":2023}"#);
        for broken in [b"".as_slice(), b"\0\0\0", b"{"] {
            std::fs::write(&path, broken).unwrap();
            assert!(matches!(
                read(&mut s),
                Err(DataError::MissingFromCache { .. })
            ));
        }
        assert_eq!(script.requests().len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_refresh_does_not_destroy_the_previous_listing() {
        let root = temp_dir("index-refresh");
        let url = "https://h.test/list.json";
        let script = Script::new(vec![ok(200, vec![], b"[2023]"), ok(200, vec![], b"[2024,")]);
        let mut s = session(&script, &root, NetworkMode::Online);
        s.index_max_age = std::time::Duration::ZERO;
        let read = |s: &mut DataSession| s.index_text(url, "test listing", Expect::Json);
        assert_eq!(read(&mut s).unwrap().text, "[2023]");
        assert!(matches!(read(&mut s), Err(DataError::Invalid(_))));
        s.set_mode(NetworkMode::Offline);
        assert_eq!(read(&mut s).unwrap().text, "[2023]");
        assert_eq!(script.requests().len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn colliding_index_names_do_not_reuse_another_url() {
        let root = temp_dir("index-collision");
        let first = "https://h.test/a?x=1";
        let second = "https://h.test/a_x_1";
        let script = Script::new(vec![ok(200, vec![], b"first"), ok(200, vec![], b"second")]);
        let mut s = session(&script, &root, NetworkMode::Online);
        assert_eq!(s.cache.index_path(first), s.cache.index_path(second));
        assert_eq!(
            s.index_text(first, "first", Expect::Html).unwrap().text,
            "first"
        );
        assert_eq!(
            s.index_text(second, "second", Expect::Html).unwrap().text,
            "second"
        );
        s.set_mode(NetworkMode::Offline);
        assert!(matches!(
            s.index_text(first, "first", Expect::Html),
            Err(DataError::MissingFromCache { .. })
        ));
        assert_eq!(script.requests().len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn download_then_reuse_then_offline() {
        let root = temp_dir("session");
        let script = Script::new(vec![ok(200, vec![], b"a,b\n1,2\n")]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let got = s.ensure_files(&[spec("f.csv")]).unwrap();
        assert_eq!(got[0].record.cache_status, CacheStatus::Downloaded);
        assert_eq!(got[0].record.sha256, sha256::sha256_hex(b"a,b\n1,2\n"));
        assert_eq!(got[0].record.cache_path, "test-ds/2024/f.csv");
        assert_eq!(s.stats().files_downloaded, 1);

        // Second session: nothing is downloaded (the script has no replies left).
        let mut s2 = session(&script, &root, NetworkMode::Online);
        let got2 = s2.ensure_files(&[spec("f.csv")]).unwrap();
        assert_eq!(got2[0].record.cache_status, CacheStatus::Reused);
        assert_eq!(got2[0].record.retrieved_utc, got[0].record.retrieved_utc);
        assert_eq!(s2.stats().requests, 0);

        // Offline: reports every missing file, not just the first.
        let mut s3 = session(&script, &root, NetworkMode::Offline);
        let e = s3
            .ensure_files(&[spec("f.csv"), spec("g.csv"), spec("h.csv")])
            .unwrap_err();
        match e {
            DataError::MissingFromCache { items } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].cache_path, "test-ds/2024/g.csv");
                assert_eq!(items[1].url, "https://h.test/h.csv");
            }
            other => panic!("{other}"),
        }
        assert_eq!(s3.stats().requests, 0);

        // A corrupted cache file is caught on reuse.
        std::fs::write(root.join("test-ds/2024/f.csv"), b"a,b\n1,3\n").unwrap();
        let e = s3.ensure_files(&[spec("f.csv")]).unwrap_err().to_string();
        assert!(e.contains("no longer matches its recorded SHA-256"), "{e}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn publisher_checksum_over_gunzipped_content() {
        use std::io::Write;
        let root = temp_dir("checksum");
        let csv = b"w_geocode,C000\n500070001001000,5\n";
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(csv).unwrap();
        let gz = gz.finish().unwrap();
        let good = format!("{}  f.csv\n", sha256::sha256_hex(csv));
        let bad = format!("{}  f.csv\n", sha256::sha256_hex(b"other"));
        let mut sp = spec("f.csv.gz");
        sp.checksum = Some(ChecksumSpec {
            url: "https://h.test/f.csv.sha256sum".into(),
            covers_gunzipped: true,
        });

        let script = Script::new(vec![ok(200, vec![], &gz), ok(200, vec![], good.as_bytes())]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let got = s.ensure_files(std::slice::from_ref(&sp)).unwrap();
        let pc = got[0].record.publisher_checksum.as_ref().unwrap();
        assert!(pc.verified);
        assert_eq!(pc.expected, sha256::sha256_hex(csv));
        std::fs::remove_dir_all(&root).ok();

        // A mismatch is retried once, then reported, and nothing is cached.
        let script = Script::new(vec![
            ok(200, vec![], &gz),
            ok(200, vec![], bad.as_bytes()),
            ok(200, vec![], &gz),
            ok(200, vec![], bad.as_bytes()),
        ]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let e = s.ensure_files(std::slice::from_ref(&sp)).unwrap_err();
        assert!(matches!(e, DataError::ChecksumMismatch { .. }), "{e}");
        assert!(!root.join("test-ds/2024/f.csv.gz").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn index_cache_and_discovery() {
        let root = temp_dir("index");
        let listing =
            r#"<a href="2023/">2023/</a><a href="2024/">2024/</a><a href="2025/">2025/</a>"#;
        let script = Script::new(vec![ok(200, vec![], listing.as_bytes())]);
        let mut s = session(&script, &root, NetworkMode::Online);
        let v = s
            .discover_year(
                YearChoice::Latest,
                "test data",
                "https://h.test/",
                "",
                "/",
                |_, y| Ok((y <= 2024).then(|| format!("file for {y} found"))),
            )
            .unwrap();
        assert_eq!(v.year, 2024);
        assert!(
            v.method
                .contains("newer year folder(s) 2025 do not yet have it"),
            "{}",
            v.method
        );
        // The listing is cached: a second discovery sends no request.
        let before = s.stats().requests;
        let v2 = s
            .discover_year(
                YearChoice::Latest,
                "test data",
                "https://h.test/",
                "",
                "/",
                |_, _| Ok(Some("ok".into())),
            )
            .unwrap();
        assert_eq!(v2.year, 2025);
        assert_eq!(s.stats().requests, before);
        // Override reads nothing.
        let v3 = s
            .discover_year(
                YearChoice::Year(2019),
                "test data",
                "https://h.test/",
                "",
                "/",
                |_, _| unreachable!(),
            )
            .unwrap();
        assert_eq!(v3.year, 2019);
        assert!(v3.method.contains("override"));
        // Offline with no cached listing names it.
        let mut off = session(&Script::new(vec![]), &root, NetworkMode::Offline);
        let e = off
            .index_text("https://h.test/other/", "listing for other", Expect::Html)
            .unwrap_err();
        assert!(e.to_string().contains("listing for other"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sha256sum_parsing() {
        let h = "63525e6436e790820882722157f4ead0688c7e62f047a91a3ded202efab30168";
        assert_eq!(
            parse_sha256sum(&format!("{h}  vt_xwalk.csv\n"), "vt_xwalk.csv").as_deref(),
            Some(h)
        );
        assert_eq!(
            parse_sha256sum(&format!("{h} *vt_xwalk.csv"), "vt_xwalk.csv").as_deref(),
            Some(h)
        );
        assert_eq!(
            parse_sha256sum(&format!("{h}  other.csv"), "vt_xwalk.csv"),
            None
        );
        assert_eq!(
            parse_sha256sum("nothex  vt_xwalk.csv", "vt_xwalk.csv"),
            None
        );
    }
}

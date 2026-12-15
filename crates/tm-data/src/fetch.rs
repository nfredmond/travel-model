//! Downloading with bounded retries, `Retry-After`, resumable transfers,
//! HTML-error-page detection, progress reports, and cancellation.
//!
//! Each fetcher makes one request at a time. A failed transfer is retried up to
//! [`RetryPolicy::max_attempts`] times in total, with exponential backoff. When
//! the server supports byte ranges, a broken transfer resumes where it stopped
//! (guarded by `If-Range`, so a file that changed on the server starts over).
//! [`Fetcher::download_resumable`] also saves its resume state on disk while
//! bytes arrive, so a later run continues even after the process was killed.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{DataError, Result};
use crate::http::{HttpRequest, HttpResponse, Transport};
use crate::secret::{ApiKey, Scrubber, redact_url};
use crate::sha256::Sha256;
use crate::utc;

/// How many times to try, and how long to wait between tries.
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    /// Total attempts per request, including the first.
    pub max_attempts: u32,
    /// Wait before the second attempt; doubles each time after.
    pub base_delay: Duration,
    /// Upper bound on the backoff wait.
    pub max_delay: Duration,
    /// Longest `Retry-After` the fetcher will honor. A server asking for a
    /// longer wait gets an error instead of a hung progress bar.
    pub max_retry_after: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            base_delay: Duration::from_secs(2),
            max_delay: Duration::from_secs(30),
            max_retry_after: Duration::from_secs(300),
        }
    }
}

/// A progress report for one download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress<'a> {
    /// Concurrent file slot, stable through retries. Zero for serial fetches.
    pub slot: usize,
    /// What is being downloaded, in plain language.
    pub label: &'a str,
    /// Bytes received so far for this file (including resumed bytes).
    pub bytes_done: u64,
    /// Total size when the server reported it.
    pub bytes_total: Option<u64>,
}

/// Progress callback.
pub type ProgressCallback = Box<dyn FnMut(&Progress<'_>) + Send>;

/// A flag the app sets to stop downloads. Cloning shares the flag.
#[derive(Clone, Debug, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }
    /// Asks every download sharing this flag to stop.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// Clears the flag so later downloads can run.
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What kind of body a request expects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    /// A data file. A web page in its place is an error.
    Data,
    /// JSON. A web page in its place is an error.
    Json,
    /// A web page, such as a directory listing.
    Html,
}

/// Counters for one session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FetchStats {
    /// HTTP requests sent, including retries and range probes.
    pub requests: u64,
    /// Body bytes received.
    pub bytes_received: u64,
    /// Complete files written to the cache by a download.
    pub files_downloaded: u64,
}

/// Facts about a completed download.
#[derive(Clone, Debug)]
pub struct DownloadInfo {
    pub size: u64,
    pub sha256: String,
    /// URL after redirects, redacted.
    pub final_url: String,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
    /// True when part of the file came from a resumed transfer.
    pub resumed: bool,
}

/// Bytes from a range request.
#[derive(Clone, Debug)]
pub struct RangeBytes {
    pub start: u64,
    pub bytes: Vec<u8>,
    /// Size of the whole file on the server.
    pub total_len: u64,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
}

enum Outcome {
    Ok(HttpResponse),
    Retry(Duration, DataError),
    Fail(DataError),
}

/// Where a download writes. Appending only, so a hash can run alongside.
trait Sink {
    fn len(&self) -> u64;
    fn reset(&mut self) -> io::Result<()>;
    fn append(&mut self, b: &[u8]) -> io::Result<()>;
    /// Called after each append. A sink that keeps resume state on disk
    /// decides here whether a save is due; other sinks do nothing.
    fn checkpoint(&mut self, _at: &ResumePoint<'_>) {}
}

/// What a later run needs to ask for the rest of a file.
struct ResumePoint<'a> {
    /// The URL after redirects, when a response has given one.
    resume_url: Option<&'a str>,
    /// The strong validator the bytes were read under.
    validator: Option<&'a str>,
    /// True when the server has offered byte ranges.
    accept_ranges: bool,
}

/// A resumable download saves its resume state at least every 2 seconds while
/// bytes arrive, so a killed process repeats at most about 2 seconds of
/// transfer. Each save forces the partial file to disk, which costs a disk
/// flush; one flush every 2 seconds is cheap, while one per 64 KiB read would
/// slow a 3.4 GB extract.
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(2);

/// It also saves after every 64 MiB, whichever comes first, so a fast link
/// repeats at most 64 MiB (about half a second at 1 Gbit/s).
const CHECKPOINT_BYTES: u64 = 64 * 1024 * 1024;

/// When [`ResumableSink`] saves resume state. Tests shorten these.
#[derive(Clone, Copy, Debug)]
struct CheckpointPolicy {
    /// Save after this many new bytes.
    bytes: u64,
    /// Save after this much time, once any new bytes have arrived.
    interval: Duration,
}

impl Default for CheckpointPolicy {
    fn default() -> Self {
        Self {
            bytes: CHECKPOINT_BYTES,
            interval: CHECKPOINT_INTERVAL,
        }
    }
}

struct VecSink(Vec<u8>);
impl Sink for VecSink {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn reset(&mut self) -> io::Result<()> {
        self.0.clear();
        Ok(())
    }
    fn append(&mut self, b: &[u8]) -> io::Result<()> {
        self.0.extend_from_slice(b);
        Ok(())
    }
}

struct FileSink {
    file: File,
    len: u64,
}
impl Sink for FileSink {
    fn len(&self) -> u64 {
        self.len
    }
    fn reset(&mut self) -> io::Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.len = 0;
        Ok(())
    }
    fn append(&mut self, b: &[u8]) -> io::Result<()> {
        self.file.write_all(b)?;
        self.len += b.len() as u64;
        Ok(())
    }
}

/// The file sink for [`Fetcher::download_resumable`]. While bytes arrive it
/// saves resume state beside the partial file, so a process that is killed
/// (Task Manager, a crash, a power cut) leaves enough behind for the next run
/// to continue. The saved byte count never exceeds the bytes already forced
/// to disk in the partial file.
struct ResumableSink {
    inner: FileSink,
    state_path: PathBuf,
    /// The URL the caller asked for.
    url: String,
    /// Where to ask for the rest when no response has given a final URL.
    fallback_url: String,
    policy: CheckpointPolicy,
    /// Byte count and validator in the state file this sink last wrote.
    saved: Option<(u64, String)>,
    saved_at: Instant,
}

impl Sink for ResumableSink {
    fn len(&self) -> u64 {
        self.inner.len
    }
    fn reset(&mut self) -> io::Result<()> {
        // Remove the state before cutting the file, so the state never
        // claims bytes the file no longer holds.
        remove_if_present(&self.state_path)?;
        self.saved = None;
        self.inner.reset()
    }
    fn append(&mut self, b: &[u8]) -> io::Result<()> {
        self.inner.append(b)
    }
    fn checkpoint(&mut self, at: &ResumePoint<'_>) {
        let (Some(validator), true) = (at.validator, at.accept_ranges) else {
            return;
        };
        let len = self.inner.len;
        let due = match &self.saved {
            // The first save comes as soon as there are bytes to keep.
            None => len > 0,
            Some((n, v)) => {
                len > *n
                    && (v != validator
                        || len - n >= self.policy.bytes
                        || self.saved_at.elapsed() >= self.policy.interval)
            }
        };
        if !due {
            return;
        }
        // Force the bytes to disk before recording their count. If that
        // fails, keep the older state, which still describes bytes on disk.
        let file = &mut self.inner.file;
        if file.flush().and_then(|()| file.sync_data()).is_err() {
            return;
        }
        let st = PartialState {
            url: self.url.clone(),
            resume_url: at.resume_url.unwrap_or(&self.fallback_url).to_string(),
            validator: validator.to_string(),
            bytes: len,
        };
        if write_state(&self.state_path, &st).is_ok() {
            self.saved = Some((len, st.validator));
            self.saved_at = Instant::now();
        }
    }
}

/// Removes a file; one that is already gone counts as removed.
fn remove_if_present(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Writes resume state through a temporary name and a rename, as
/// `cache::write_atomic` does. The temporary file is synced first, so the
/// rename never puts a half-written state in place.
fn write_state(path: &Path, st: &PartialState) -> io::Result<()> {
    let json = serde_json::to_string_pretty(st).expect("state serializes");
    let tmp = part_path(path);
    let written = File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(json.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Prepares `partial` to resume after its first `keep` bytes: cuts off any
/// bytes past `keep` and returns the hash of the bytes kept. Fails when the
/// file holds fewer than `keep` bytes.
fn keep_prefix(partial: &Path, keep: u64) -> io::Result<Sha256> {
    let mut f = OpenOptions::new().read(true).write(true).open(partial)?;
    if f.metadata()?.len() > keep {
        f.set_len(keep)?;
        f.sync_all()?;
    }
    let mut hasher = Sha256::new();
    let mut r = io::BufReader::with_capacity(1 << 20, (&mut f).take(keep));
    let mut buf = vec![0u8; 1 << 20];
    let mut read = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        read += n as u64;
    }
    if read != keep {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the partial file is shorter than its saved state",
        ));
    }
    Ok(hasher)
}

/// The downloader.
pub struct Fetcher {
    transport: Arc<dyn Transport>,
    retry: RetryPolicy,
    cancel: CancelFlag,
    slot: usize,
    progress: Option<Arc<Mutex<ProgressCallback>>>,
    sleeper: Arc<dyn Fn(Duration) + Send + Sync>,
    scrubber: Scrubber,
    api_key: Option<ApiKey>,
    stats: FetchStats,
    /// When `download_resumable` saves resume state during a transfer.
    checkpoint: CheckpointPolicy,
}

impl Fetcher {
    pub fn new(transport: Box<dyn Transport>, retry: RetryPolicy) -> Self {
        Self {
            transport: Arc::from(transport),
            retry,
            cancel: CancelFlag::new(),
            slot: 0,
            progress: None,
            sleeper: Arc::new(std::thread::sleep),
            scrubber: Scrubber::default(),
            api_key: None,
            stats: FetchStats::default(),
            checkpoint: CheckpointPolicy::default(),
        }
    }

    /// Replaces the sleep function (tests use one that records waits).
    pub fn set_sleeper(&mut self, f: Box<dyn Fn(Duration) + Send + Sync>) {
        self.sleeper = Arc::from(f);
    }

    pub fn set_progress(&mut self, f: Option<ProgressCallback>) {
        self.progress = f.map(|cb| Arc::new(Mutex::new(cb)));
    }

    /// One independent public source. Keep the same client, retry rules,
    /// progress sink and stop flag. Only the original session can send a key.
    pub(crate) fn public_source(&self, slot: usize) -> Self {
        Self {
            transport: self.transport.clone(),
            retry: self.retry.clone(),
            cancel: self.cancel.clone(),
            slot,
            progress: self.progress.clone(),
            sleeper: self.sleeper.clone(),
            scrubber: self.scrubber.clone(),
            api_key: None,
            stats: FetchStats::default(),
            checkpoint: self.checkpoint,
        }
    }

    pub(crate) fn add_stats(&mut self, other: FetchStats) {
        self.stats.requests += other.requests;
        self.stats.bytes_received += other.bytes_received;
        self.stats.files_downloaded += other.files_downloaded;
    }

    /// The flag that cancels this fetcher's downloads.
    pub fn cancel_flag(&self) -> CancelFlag {
        self.cancel.clone()
    }

    /// Shares an existing cancel flag.
    pub fn set_cancel_flag(&mut self, flag: CancelFlag) {
        self.cancel = flag;
    }

    /// Supplies the Census API key. It is also registered for scrubbing.
    pub fn set_api_key(&mut self, key: Option<ApiKey>) {
        if let Some(k) = &key {
            self.scrubber.add(k);
        }
        self.api_key = key;
    }

    pub fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn stats(&self) -> FetchStats {
        self.stats
    }

    pub(crate) fn note_file_downloaded(&mut self) {
        self.stats.files_downloaded += 1;
    }

    /// Redacts a URL and scrubs any registered secret from it.
    pub(crate) fn redact(&self, url: &str) -> String {
        self.scrubber.scrub(&redact_url(url))
    }

    fn request_url(&self, url: &str, with_key: bool) -> Result<String> {
        if !with_key {
            return Ok(url.to_string());
        }
        let key = self.api_key.as_ref().ok_or(DataError::NoApiKey)?;
        let sep = if url.contains('?') { '&' } else { '?' };
        Ok(format!("{url}{sep}key={}", key.expose()))
    }

    fn check_cancel(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(DataError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Sleeps in short slices so a cancel takes effect quickly.
    fn sleep(&self, d: Duration) -> Result<()> {
        let slice = Duration::from_millis(200);
        let mut left = d;
        while !left.is_zero() {
            self.check_cancel()?;
            let s = left.min(slice);
            (self.sleeper)(s);
            left -= s;
        }
        self.check_cancel()
    }

    fn backoff(&self, attempt: u32) -> Duration {
        let factor = 1u32 << (attempt.saturating_sub(1)).min(16);
        self.retry
            .base_delay
            .saturating_mul(factor)
            .min(self.retry.max_delay)
    }

    fn report(&mut self, label: &str, done: u64, total: Option<u64>) {
        if let Some(progress) = &self.progress {
            let mut cb = progress.lock().unwrap_or_else(|p| p.into_inner());
            cb(&Progress {
                slot: self.slot,
                label,
                bytes_done: done,
                bytes_total: total,
            });
        }
    }

    /// Clear a stopped transfer from the display while other sources finish.
    pub(crate) fn end_source(&mut self, label: &str) {
        self.report(label, 0, Some(0));
    }

    /// Sends one request and classifies the result.
    fn send_once(&mut self, req: &HttpRequest, display: &str, attempt: u32) -> Outcome {
        self.stats.requests += 1;
        match self.transport.send(req) {
            Err(e) => Outcome::Retry(
                self.backoff(attempt),
                DataError::Transport {
                    url: display.to_string(),
                    message: self.scrubber.scrub(&e.message),
                },
            ),
            Ok(resp) => {
                let s = resp.status;
                if (200..300).contains(&s) {
                    return Outcome::Ok(resp);
                }
                let err = DataError::Http {
                    url: display.to_string(),
                    status: s,
                };
                if matches!(s, 408 | 425 | 429 | 500 | 502 | 503 | 504) {
                    let wait = match resp.header("retry-after").and_then(parse_retry_after) {
                        Some(w) => {
                            if w > self.retry.max_retry_after {
                                return Outcome::Fail(DataError::Transport {
                                    url: display.to_string(),
                                    message: format!(
                                        "the server is busy (HTTP {s}) and asked to wait {} \
                                         seconds, longer than the {}-second limit; try again later",
                                        w.as_secs(),
                                        self.retry.max_retry_after.as_secs()
                                    ),
                                });
                            }
                            w
                        }
                        None => self.backoff(attempt),
                    };
                    Outcome::Retry(wait, err)
                } else {
                    Outcome::Fail(err)
                }
            }
        }
    }

    /// Sends with retries until a 2xx response arrives.
    fn open(&mut self, req: &HttpRequest, display: &str) -> Result<(HttpResponse, u32)> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.check_cancel()?;
            match self.send_once(req, display, attempt) {
                Outcome::Ok(r) => return Ok((r, attempt)),
                Outcome::Fail(e) => return Err(e),
                Outcome::Retry(wait, e) => {
                    if attempt >= self.retry.max_attempts {
                        return Err(e);
                    }
                    self.sleep(wait)?;
                }
            }
        }
    }

    /// Downloads a URL into memory. For listings, checksum files, and API
    /// responses. `max_bytes` guards against a runaway body.
    pub fn get_bytes(
        &mut self,
        url: &str,
        with_key: bool,
        expect: Expect,
        label: &str,
        max_bytes: u64,
    ) -> Result<(Vec<u8>, DownloadInfo)> {
        let mut sink = VecSink(Vec::new());
        let info = self.transfer(url, with_key, expect, label, &mut sink, Some(max_bytes))?;
        Ok((sink.0, info))
    }

    /// Downloads a URL to `dest` through a temporary `.part` file that is
    /// renamed into place only when the transfer is complete.
    pub fn download_to_file(
        &mut self,
        url: &str,
        with_key: bool,
        expect: Expect,
        label: &str,
        dest: &Path,
    ) -> Result<DownloadInfo> {
        let part = part_path(dest);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(|e| DataError::io(dir, &e))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .map_err(|e| DataError::io(&part, &e))?;
        let mut sink = FileSink { file, len: 0 };
        let result = self.transfer(url, with_key, expect, label, &mut sink, None);
        let info = match result {
            Ok(i) => i,
            Err(e) => {
                drop(sink);
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
        };
        sink.file.sync_all().map_err(|e| DataError::io(&part, &e))?;
        drop(sink);
        std::fs::rename(&part, dest).map_err(|e| DataError::io(dest, &e))?;
        Ok(info)
    }

    /// Downloads a URL to `dest` so that an interrupted transfer can be
    /// resumed by a later run, not only within this one. Bytes go to
    /// `<dest>.partial`. Once the server has offered byte ranges and a strong
    /// validator, the URL after redirects, the validator, and the byte count
    /// are saved in `<dest>.partial.json`: right after the first bytes, then
    /// every 2 seconds or 64 MiB while bytes arrive, and again when a transfer
    /// fails or is cancelled. A process that is killed therefore leaves state
    /// a few seconds old at most. Each save first forces the partial file to
    /// disk and then replaces the state file by a rename, so the saved count
    /// never exceeds the bytes on disk.
    ///
    /// The next call for the same URL keeps the smaller of the saved count
    /// and the partial file's length (cutting off any bytes past it),
    /// re-hashes those bytes, and asks for the rest with `Range` and
    /// `If-Range`; a server whose file has changed answers with the whole
    /// file, which replaces the partial one. State that does not fit its
    /// partial file, or no validator at all, discards the partial file, so a
    /// restart is always safe.
    pub fn download_resumable(
        &mut self,
        url: &str,
        expect: Expect,
        label: &str,
        dest: &Path,
    ) -> Result<DownloadInfo> {
        let partial = suffixed(dest, ".partial");
        let state_path = suffixed(dest, ".partial.json");
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(|e| DataError::io(dir, &e))?;
        }
        let mut state = TransferState::default();
        let mut request = url.to_string();
        let mut start_len = 0u64;
        let saved: Option<PartialState> = std::fs::read_to_string(&state_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let on_disk = std::fs::metadata(&partial).map(|m| m.len()).ok();
        if let (Some(st), Some(disk)) = (saved, on_disk)
            && st.url == url
        {
            // Trust no more bytes than the state recorded and the file holds.
            let keep = st.bytes.min(disk);
            if keep > 0
                && let Ok(hasher) = keep_prefix(&partial, keep)
            {
                state.hasher = hasher;
                state.validator = Some(st.validator);
                state.accept_ranges = true;
                request = st.resume_url;
                start_len = keep;
            }
        }
        if start_len == 0 {
            let _ = std::fs::remove_file(&state_path);
            let _ = std::fs::remove_file(&partial);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(start_len == 0)
            .open(&partial)
            .map_err(|e| DataError::io(&partial, &e))?;
        file.seek(SeekFrom::Start(start_len))
            .map_err(|e| DataError::io(&partial, &e))?;
        let mut sink = ResumableSink {
            inner: FileSink {
                file,
                len: start_len,
            },
            state_path: state_path.clone(),
            url: url.to_string(),
            fallback_url: request.clone(),
            policy: self.checkpoint,
            saved: None,
            saved_at: Instant::now(),
        };
        let result =
            self.transfer_with(&request, false, expect, label, &mut sink, None, &mut state);
        let synced = sink.inner.file.sync_all().is_ok();
        let len = sink.inner.len;
        drop(sink);
        match result {
            Ok(info) => {
                let _ = std::fs::remove_file(&state_path);
                std::fs::rename(&partial, dest).map_err(|e| DataError::io(dest, &e))?;
                Ok(info)
            }
            Err(e) => {
                let gone = matches!(
                    e,
                    DataError::Http {
                        status: 404 | 410 | 416,
                        ..
                    }
                );
                if start_len > 0 && gone {
                    // The file the partial copy came from is no longer
                    // served; start over from the original URL once.
                    let _ = std::fs::remove_file(&state_path);
                    let _ = std::fs::remove_file(&partial);
                    return self.download_resumable(url, expect, label, dest);
                }
                match (&state.validator, state.accept_ranges && len > 0) {
                    (Some(v), true) => {
                        // Without a sync, keep the last periodic state, which
                        // still describes bytes known to be on disk.
                        if synced {
                            let st = PartialState {
                                url: url.to_string(),
                                resume_url: state.final_url.clone().unwrap_or(request),
                                validator: v.clone(),
                                bytes: len,
                            };
                            let _ = write_state(&state_path, &st);
                        }
                    }
                    _ => {
                        let _ = std::fs::remove_file(&state_path);
                        let _ = std::fs::remove_file(&partial);
                    }
                }
                Err(e)
            }
        }
    }

    fn transfer(
        &mut self,
        url: &str,
        with_key: bool,
        expect: Expect,
        label: &str,
        sink: &mut dyn Sink,
        max_bytes: Option<u64>,
    ) -> Result<DownloadInfo> {
        let mut state = TransferState::default();
        self.transfer_with(url, with_key, expect, label, sink, max_bytes, &mut state)
    }

    /// The transfer loop. `state` starts empty for a fresh download, or with
    /// the hash of bytes already in `sink` and the validator they were read
    /// under; it is kept current so a caller can save it after a failure.
    #[allow(clippy::too_many_arguments)]
    fn transfer_with(
        &mut self,
        url: &str,
        with_key: bool,
        expect: Expect,
        label: &str,
        sink: &mut dyn Sink,
        max_bytes: Option<u64>,
        state: &mut TransferState,
    ) -> Result<DownloadInfo> {
        let full = self.request_url(url, with_key)?;
        let display = self.redact(&full);
        let TransferState {
            hasher,
            validator,
            accept_ranges,
            final_url: learned_url,
        } = state;
        let mut resumed = false;
        let mut attempt = 0u32;
        let mut buf = vec![0u8; 64 * 1024];

        loop {
            attempt += 1;
            self.check_cancel()?;
            let have = sink.len();
            let mut req = HttpRequest::get(full.clone());
            let ranged = have > 0 && *accept_ranges && validator.is_some();
            if ranged {
                req.range = Some((have, None));
                req.if_range = validator.clone();
            } else if have > 0 {
                sink.reset().map_err(|e| sink_err(&display, &e))?;
                *hasher = Sha256::new();
            }
            let resp = match self.send_once(&req, &display, attempt) {
                Outcome::Ok(r) => r,
                Outcome::Fail(e) => return Err(e),
                Outcome::Retry(wait, e) => {
                    if attempt >= self.retry.max_attempts {
                        return Err(e);
                    }
                    self.sleep(wait)?;
                    continue;
                }
            };
            let mut resp = resp;

            // If-Range should make a changed representation return 200. Some
            // servers still return 206, so reject an explicit contradiction
            // before joining the new bytes to the saved prefix.
            let changed_validator = ranged
                && resp.status == 206
                && validator.as_deref().is_some_and(|saved| {
                    let header = if saved.starts_with('"') {
                        "etag"
                    } else {
                        "last-modified"
                    };
                    resp.header(header).is_some_and(|current| current != saved)
                });
            if changed_validator {
                sink.reset().map_err(|e| sink_err(&display, &e))?;
                *hasher = Sha256::new();
                *validator = None;
                *accept_ranges = false;
                resumed = false;
                if attempt >= self.retry.max_attempts {
                    return Err(DataError::Transport {
                        url: display,
                        message: "the server changed the validator during a resumed transfer"
                            .into(),
                    });
                }
                continue;
            }

            // Work out where this body starts.
            let total: Option<u64> = if ranged && resp.status == 206 {
                match resp.header("content-range").and_then(parse_content_range) {
                    Some((start, _, t)) if start == have => {
                        resumed = true;
                        t
                    }
                    _ => {
                        // Not the range asked for: start over without ranges.
                        sink.reset().map_err(|e| sink_err(&display, &e))?;
                        *hasher = Sha256::new();
                        *accept_ranges = false;
                        if attempt >= self.retry.max_attempts {
                            return Err(DataError::Transport {
                                url: display,
                                message: "the server returned an unexpected byte range".into(),
                            });
                        }
                        continue;
                    }
                }
            } else if resp.status == 200 {
                if have > 0 {
                    sink.reset().map_err(|e| sink_err(&display, &e))?;
                    *hasher = Sha256::new();
                }
                resp.header("content-length")
                    .and_then(|v| v.trim().parse::<u64>().ok())
            } else {
                return Err(DataError::Http {
                    url: display,
                    status: resp.status,
                });
            };
            *accept_ranges = resp
                .header("accept-ranges")
                .map(|v| v.trim().eq_ignore_ascii_case("bytes"))
                .unwrap_or(*accept_ranges);
            let etag = resp.header("etag").map(str::to_string);
            let last_modified = resp.header("last-modified").map(str::to_string);
            *validator = etag
                .clone()
                .filter(|e| !e.starts_with("W/"))
                .or_else(|| last_modified.clone());
            let content_type = resp.header("content-type").map(str::to_string);
            let final_url = self.redact(&resp.final_url);
            *learned_url = Some(final_url.clone());

            // Read the body.
            let mut sniffed = sink.len() > 0 || expect == Expect::Html;
            let mut head: Vec<u8> = Vec::new();
            let mut last_report = 0u64;
            let mut broken: Option<io::Error> = None;
            loop {
                if self.cancel.is_cancelled() {
                    return Err(DataError::Cancelled);
                }
                let n = match resp.body.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        broken = Some(e);
                        break;
                    }
                };
                self.stats.bytes_received += n as u64;
                // Include bytes still held for HTML detection. A response
                // shorter than 512 bytes must obey the same limit as a large one.
                if let Some(m) = max_bytes
                    && sink
                        .len()
                        .saturating_add(head.len() as u64)
                        .saturating_add(n as u64)
                        > m
                {
                    return Err(DataError::Transport {
                        url: display,
                        message: format!("the response is larger than the {m}-byte limit"),
                    });
                }
                let chunk = &buf[..n];
                if !sniffed {
                    head.extend_from_slice(chunk);
                    if head.len() < 512 {
                        continue;
                    }
                    if looks_like_html(&head, content_type.as_deref()) {
                        return Err(DataError::HtmlInsteadOfData { url: display });
                    }
                    sniffed = true;
                    sink.append(&head).map_err(|e| sink_err(&display, &e))?;
                    hasher.update(&head);
                    head.clear();
                } else {
                    sink.append(chunk).map_err(|e| sink_err(&display, &e))?;
                    hasher.update(chunk);
                }
                sink.checkpoint(&ResumePoint {
                    resume_url: learned_url.as_deref(),
                    validator: validator.as_deref(),
                    accept_ranges: *accept_ranges,
                });
                if let Some(m) = max_bytes
                    && sink.len() > m
                {
                    return Err(DataError::Transport {
                        url: display,
                        message: format!("the response is larger than the {m}-byte limit"),
                    });
                }
                if sink.len() - last_report >= 256 * 1024 {
                    last_report = sink.len();
                    let done = sink.len();
                    self.report(label, done, total);
                }
            }
            if !sniffed && broken.is_none() {
                if looks_like_html(&head, content_type.as_deref()) {
                    return Err(DataError::HtmlInsteadOfData { url: display });
                }
                sink.append(&head).map_err(|e| sink_err(&display, &e))?;
                hasher.update(&head);
            } else if !sniffed {
                // Broken before 512 bytes arrived: discard and retry from zero.
                head.clear();
            }
            let short = match total {
                Some(t) => sink.len() < t,
                None => false,
            };
            if broken.is_some() || short {
                let message = match &broken {
                    Some(e) => self.scrubber.scrub(&e.to_string()),
                    None => format!(
                        "the connection closed after {} of {} bytes",
                        sink.len(),
                        total.unwrap_or(0)
                    ),
                };
                if attempt >= self.retry.max_attempts {
                    return Err(DataError::Transport {
                        url: display,
                        message,
                    });
                }
                let wait = self.backoff(attempt);
                self.sleep(wait)?;
                continue;
            }
            if let Some(t) = total
                && sink.len() > t
            {
                return Err(DataError::Transport {
                    url: display,
                    message: format!("received {} bytes, more than the {t} announced", sink.len()),
                });
            }
            let size = sink.len();
            self.report(label, size, total.or(Some(size)));
            return Ok(DownloadInfo {
                size,
                sha256: std::mem::take(hasher).finalize_hex(),
                final_url,
                last_modified,
                etag,
                resumed,
            });
        }
    }

    /// Fetches bytes `start..=end` of a file with a range request. Returns
    /// `Ok(None)` when the server ignores the range (answers 200), so the
    /// caller can fall back to a full download; the 200 body is not read.
    pub fn get_range(&mut self, url: &str, start: u64, end: u64) -> Result<Option<RangeBytes>> {
        let display = self.redact(url);
        let req = HttpRequest {
            url: url.to_string(),
            range: Some((start, Some(end))),
            if_range: None,
        };
        let mut attempt_total = 0u32;
        loop {
            let (mut resp, attempts) = self.open(&req, &display)?;
            attempt_total += attempts;
            if resp.status != 206 {
                return Ok(None);
            }
            let Some((s, _e, Some(total))) =
                resp.header("content-range").and_then(parse_content_range)
            else {
                return Ok(None);
            };
            if s != start {
                return Ok(None);
            }
            let last_modified = resp.header("last-modified").map(str::to_string);
            let etag = resp.header("etag").map(str::to_string);
            let want = (end.min(total.saturating_sub(1)) + 1).saturating_sub(start);
            let mut bytes = Vec::with_capacity(want as usize);
            let res = (&mut resp.body).take(want + 1).read_to_end(&mut bytes);
            self.check_cancel()?;
            self.stats.bytes_received += bytes.len() as u64;
            match res {
                Ok(_) if bytes.len() as u64 == want => {
                    return Ok(Some(RangeBytes {
                        start,
                        bytes,
                        total_len: total,
                        last_modified,
                        etag,
                    }));
                }
                Ok(_) | Err(_) => {
                    if attempt_total >= self.retry.max_attempts {
                        return Err(DataError::Transport {
                            url: display,
                            message: format!(
                                "a range request returned {} bytes, expected {want}",
                                bytes.len()
                            ),
                        });
                    }
                    let wait = self.backoff(attempt_total);
                    self.sleep(wait)?;
                }
            }
        }
    }
}

/// What a transfer has learned so far: the hash of bytes received, the
/// validator for resuming, whether the server takes byte ranges, and the URL
/// after redirects.
#[derive(Default)]
struct TransferState {
    hasher: Sha256,
    validator: Option<String>,
    accept_ranges: bool,
    final_url: Option<String>,
}

/// Saved beside a partial download (`<dest>.partial.json`).
#[derive(serde::Serialize, serde::Deserialize)]
struct PartialState {
    /// The URL the caller asked for.
    url: String,
    /// The URL after redirects, where the rest is requested.
    resume_url: String,
    /// The ETag or Last-Modified value the bytes were read under.
    validator: String,
    bytes: u64,
}

/// `dest` with a suffix added to its file name.
pub(crate) fn suffixed(dest: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    dest.with_file_name(name)
}

fn sink_err(display: &str, e: &io::Error) -> DataError {
    DataError::Io {
        path: format!("download of {display}"),
        message: e.to_string(),
    }
}

/// The temporary path a download writes before the rename.
pub(crate) fn part_path(dest: &Path) -> std::path::PathBuf {
    let mut name = dest
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".part{}", std::process::id()));
    dest.with_file_name(name)
}

/// Parses `Retry-After` as seconds or as an HTTP-date.
pub(crate) fn parse_retry_after(v: &str) -> Option<Duration> {
    let v = v.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = utc::parse_http_date(v)?;
    let now = utc::unix_now();
    Some(Duration::from_secs(when.saturating_sub(now).max(0) as u64))
}

/// Parses `bytes start-end/total` (total may be `*`).
pub(crate) fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let v = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = v.split_once('/')?;
    let (s, e) = range.split_once('-')?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    Some((s.trim().parse().ok()?, e.trim().parse().ok()?, total))
}

/// True when a body that should be data is a web page: an HTML document
/// start in the first bytes, or a `text/html` type with markup.
pub(crate) fn looks_like_html(prefix: &[u8], content_type: Option<&str>) -> bool {
    let mut p = prefix;
    if p.starts_with(&[0xEF, 0xBB, 0xBF]) {
        p = &p[3..];
    }
    while let Some((&b, rest)) = p.split_first() {
        if b.is_ascii_whitespace() {
            p = rest;
        } else {
            break;
        }
    }
    let head: Vec<u8> = p
        .iter()
        .take(1024)
        .map(|b| b.to_ascii_lowercase())
        .collect();
    for tag in [&b"<!doctype html"[..], b"<html", b"<head", b"<body"] {
        if head.starts_with(tag) {
            return true;
        }
    }
    if head.starts_with(b"<!--") && head.windows(5).any(|w| w == b"<html") {
        return true;
    }
    let html_type = content_type
        .map(|c| c.trim().to_ascii_lowercase().starts_with("text/html"))
        .unwrap_or(false);
    html_type && head.first() == Some(&b'<')
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::http::{TransportError, TransportErrorKind};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// One scripted reply.
    pub(crate) enum Reply {
        Ok {
            status: u16,
            headers: Vec<(&'static str, String)>,
            body: Vec<u8>,
            /// Fail with an I/O error after this many body bytes.
            break_after: Option<usize>,
        },
        Err(TransportErrorKind, String),
    }

    pub(crate) fn ok(status: u16, headers: Vec<(&'static str, String)>, body: &[u8]) -> Reply {
        Reply::Ok {
            status,
            headers,
            body: body.to_vec(),
            break_after: None,
        }
    }

    /// A scripted server that records every request.
    #[derive(Clone, Default)]
    pub(crate) struct Script {
        pub replies: Arc<Mutex<VecDeque<Reply>>>,
        pub seen: Arc<Mutex<Vec<HttpRequest>>>,
    }

    impl Script {
        pub(crate) fn new(replies: Vec<Reply>) -> Self {
            Self {
                replies: Arc::new(Mutex::new(replies.into())),
                seen: Arc::default(),
            }
        }
        pub(crate) fn requests(&self) -> Vec<HttpRequest> {
            self.seen.lock().unwrap().clone()
        }
    }

    struct BrokenReader {
        data: io::Cursor<Vec<u8>>,
        left: usize,
    }
    impl Read for BrokenReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.left == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionReset,
                    "connection reset",
                ));
            }
            let n = buf.len().min(self.left);
            let got = self.data.read(&mut buf[..n])?;
            self.left -= got;
            Ok(got)
        }
    }

    impl Transport for Script {
        fn send(&self, req: &HttpRequest) -> std::result::Result<HttpResponse, TransportError> {
            self.seen.lock().unwrap().push(req.clone());
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("the script ran out of replies");
            match reply {
                Reply::Err(kind, message) => Err(TransportError { kind, message }),
                Reply::Ok {
                    status,
                    headers,
                    body,
                    break_after,
                } => {
                    let reader: Box<dyn Read + Send> = match break_after {
                        Some(n) => Box::new(BrokenReader {
                            data: io::Cursor::new(body),
                            left: n,
                        }),
                        None => Box::new(io::Cursor::new(body)),
                    };
                    Ok(HttpResponse {
                        status,
                        final_url: req.url.clone(),
                        headers: headers
                            .into_iter()
                            .map(|(k, v)| (k.to_string(), v))
                            .collect(),
                        body: reader,
                    })
                }
            }
        }
    }

    pub(crate) fn fetcher(script: &Script) -> (Fetcher, Arc<Mutex<Vec<Duration>>>) {
        let mut f = Fetcher::new(
            Box::new(script.clone()),
            RetryPolicy {
                max_attempts: 4,
                base_delay: Duration::from_secs(1),
                max_delay: Duration::from_secs(8),
                max_retry_after: Duration::from_secs(60),
            },
        );
        let waits: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let w = waits.clone();
        f.set_sleeper(Box::new(move |d| w.lock().unwrap().push(d)));
        (f, waits)
    }

    fn total_wait(w: &Arc<Mutex<Vec<Duration>>>) -> Duration {
        w.lock().unwrap().iter().sum()
    }

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| b"0123456789,|\n"[i % 13]).collect()
    }

    #[test]
    fn retries_transport_errors_with_backoff_then_succeeds() {
        let body = data(2000);
        let s = Script::new(vec![
            Reply::Err(TransportErrorKind::Timeout, "timed out".into()),
            Reply::Err(TransportErrorKind::Connect, "refused".into()),
            ok(200, vec![("content-length", "2000".into())], &body),
        ]);
        let (mut f, waits) = fetcher(&s);
        let (got, info) = f
            .get_bytes("https://h.test/a.csv", false, Expect::Data, "a", 1 << 20)
            .unwrap();
        assert_eq!(got, body);
        assert_eq!(info.sha256, crate::sha256::sha256_hex(&body));
        // Backoff 1 s then 2 s.
        assert_eq!(total_wait(&waits), Duration::from_secs(3));
        assert_eq!(f.stats().requests, 3);
    }

    #[test]
    fn gives_up_after_max_attempts() {
        let s = Script::new(vec![
            ok(503, vec![], b""),
            ok(503, vec![], b""),
            ok(503, vec![], b""),
            ok(503, vec![], b""),
        ]);
        let (mut f, waits) = fetcher(&s);
        let e = f
            .get_bytes("https://h.test/a", false, Expect::Data, "a", 100)
            .unwrap_err();
        assert!(matches!(e, DataError::Http { status: 503, .. }), "{e}");
        assert_eq!(s.requests().len(), 4);
        // 1 + 2 + 4 seconds between the four attempts.
        assert_eq!(total_wait(&waits), Duration::from_secs(7));
    }

    #[test]
    fn honors_retry_after_seconds_and_refuses_long_waits() {
        let s = Script::new(vec![
            ok(429, vec![("retry-after", "17".into())], b""),
            ok(200, vec![], b"x,y\n1,2\n"),
        ]);
        let (mut f, waits) = fetcher(&s);
        f.get_bytes("https://h.test/a", false, Expect::Data, "a", 100)
            .unwrap();
        assert_eq!(total_wait(&waits), Duration::from_secs(17));

        let s = Script::new(vec![ok(503, vec![("retry-after", "3600".into())], b"")]);
        let (mut f, _) = fetcher(&s);
        let e = f
            .get_bytes("https://h.test/a", false, Expect::Data, "a", 100)
            .unwrap_err();
        assert!(e.to_string().contains("asked to wait 3600 seconds"), "{e}");
        assert_eq!(s.requests().len(), 1);
    }

    #[test]
    fn does_not_retry_not_found() {
        let s = Script::new(vec![ok(404, vec![], b"")]);
        let (mut f, _) = fetcher(&s);
        let e = f
            .get_bytes("https://h.test/a", false, Expect::Data, "a", 100)
            .unwrap_err();
        assert!(matches!(e, DataError::Http { status: 404, .. }));
        assert_eq!(s.requests().len(), 1);
    }

    #[test]
    fn detects_html_error_page_with_status_200() {
        let page = b"\n\n<!DOCTYPE html><html><head><title>Error</title></head><body>Not found</body></html>";
        let s = Script::new(vec![ok(
            200,
            vec![("content-type", "text/html".into())],
            page,
        )]);
        let (mut f, _) = fetcher(&s);
        let e = f
            .get_bytes("https://h.test/a.zip", false, Expect::Data, "a", 1 << 20)
            .unwrap_err();
        assert!(matches!(e, DataError::HtmlInsteadOfData { .. }), "{e}");
        // The same page is fine when a listing is expected.
        let s = Script::new(vec![ok(
            200,
            vec![("content-type", "text/html".into())],
            page,
        )]);
        let (mut f, _) = fetcher(&s);
        assert!(
            f.get_bytes("https://h.test/", false, Expect::Html, "a", 1 << 20)
                .is_ok()
        );
        // A large HTML body is caught from its first bytes too.
        let mut big = b"<html>".to_vec();
        big.extend(data(100_000));
        let s = Script::new(vec![ok(200, vec![], &big)]);
        let (mut f, _) = fetcher(&s);
        assert!(matches!(
            f.get_bytes("https://h.test/a", false, Expect::Json, "a", 1 << 20),
            Err(DataError::HtmlInsteadOfData { .. })
        ));
    }

    #[test]
    fn html_sniffing_rules() {
        assert!(looks_like_html(b"\xEF\xBB\xBF  <!doctype HTML>", None));
        assert!(looks_like_html(b"<!-- banner --><html>", None));
        assert!(looks_like_html(
            b"<p>oops</p>",
            Some("text/html; charset=utf-8")
        ));
        assert!(!looks_like_html(b"GEO_ID|B11001_E001\n", Some("text/html")));
        assert!(!looks_like_html(b"PK\x03\x04", None));
        assert!(!looks_like_html(b"[[\"NAME\"]]", Some("application/json")));
    }

    #[test]
    fn resumes_a_broken_download_with_a_range_request() {
        let body = data(300_000);
        let s = Script::new(vec![
            Reply::Ok {
                status: 200,
                headers: vec![
                    ("content-length", "300000".into()),
                    ("accept-ranges", "bytes".into()),
                    ("last-modified", "Wed, 07 Oct 2026 01:45:57 GMT".into()),
                ],
                body: body.clone(),
                break_after: Some(100_000),
            },
            ok(
                206,
                vec![
                    ("content-range", "bytes 100000-299999/300000".into()),
                    ("content-length", "200000".into()),
                ],
                &body[100_000..],
            ),
        ]);
        let (mut f, _) = fetcher(&s);
        let dir = std::env::temp_dir().join(format!("tm-data-resume-{}", std::process::id()));
        let dest = dir.join("file.bin");
        let info = f
            .download_to_file("https://h.test/f", false, Expect::Data, "f", &dest)
            .unwrap();
        assert!(info.resumed);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(info.sha256, crate::sha256::sha256_hex(&body));
        let reqs = s.requests();
        assert_eq!(reqs[1].range, Some((100_000, None)));
        assert_eq!(
            reqs[1].if_range.as_deref(),
            Some("Wed, 07 Oct 2026 01:45:57 GMT")
        );
        assert!(!part_path(&dest).exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn restarts_when_server_ignores_resume_range() {
        let body = data(50_000);
        let s = Script::new(vec![
            Reply::Ok {
                status: 200,
                headers: vec![
                    ("content-length", "50000".into()),
                    ("accept-ranges", "bytes".into()),
                    ("etag", "\"abc\"".into()),
                ],
                body: body.clone(),
                break_after: Some(20_000),
            },
            // File changed on the server: If-Range fails and a full 200 comes back.
            ok(200, vec![("content-length", "50000".into())], &body),
        ]);
        let (mut f, _) = fetcher(&s);
        let (got, info) = f
            .get_bytes("https://h.test/f", false, Expect::Data, "f", 1 << 20)
            .unwrap();
        assert_eq!(got, body);
        assert!(!info.resumed);
        assert_eq!(s.requests()[1].if_range.as_deref(), Some("\"abc\""));
    }

    #[test]
    fn short_body_is_retried() {
        let body = data(10_000);
        let s = Script::new(vec![
            ok(200, vec![("content-length", "10000".into())], &body[..4000]),
            ok(200, vec![("content-length", "10000".into())], &body),
        ]);
        let (mut f, _) = fetcher(&s);
        let (got, _) = f
            .get_bytes("https://h.test/f", false, Expect::Data, "f", 1 << 20)
            .unwrap();
        assert_eq!(got, body);
    }

    #[test]
    fn cancel_stops_download_and_removes_part_file() {
        let body = data(1_000_000);
        let s = Script::new(vec![ok(
            200,
            vec![("content-length", "1000000".into())],
            &body,
        )]);
        let (mut f, _) = fetcher(&s);
        let flag = f.cancel_flag();
        let seen = Arc::new(Mutex::new(Vec::<u64>::new()));
        let seen2 = seen.clone();
        f.set_progress(Some(Box::new(move |p: &Progress<'_>| {
            seen2.lock().unwrap().push(p.bytes_done);
            assert_eq!(p.bytes_total, Some(1_000_000));
            assert_eq!(p.label, "big file");
            if p.bytes_done >= 300_000 {
                flag.cancel();
            }
        })));
        let dir = std::env::temp_dir().join(format!("tm-data-cancel-{}", std::process::id()));
        let dest = dir.join("big.bin");
        let e = f.download_to_file("https://h.test/big", false, Expect::Data, "big file", &dest);
        assert!(matches!(e, Err(DataError::Cancelled)));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty() && *seen.last().unwrap() < 1_000_000);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancel_interrupts_backoff_wait() {
        let s = Script::new(vec![ok(503, vec![("retry-after", "50".into())], b"")]);
        let (mut f, _) = fetcher(&s);
        let flag = f.cancel_flag();
        let flag2 = flag.clone();
        // The sleeper cancels on its first slice.
        f.set_sleeper(Box::new(move |_| flag2.cancel()));
        let e = f
            .get_bytes("https://h.test/a", false, Expect::Data, "a", 10)
            .unwrap_err();
        assert!(matches!(e, DataError::Cancelled));
        assert_eq!(s.requests().len(), 1);
    }

    #[test]
    fn api_key_is_sent_but_never_shown() {
        const FAKE: &str = "feedfacefeedfacefeedfacefeedfacefeedface";
        let s = Script::new(vec![
            Reply::Err(
                TransportErrorKind::Other,
                format!("Bad URI: https://api.test/data?get=X&key={FAKE}"),
            ),
            Reply::Err(TransportErrorKind::Other, format!("raw {FAKE}")),
            ok(500, vec![], b""),
            ok(500, vec![], b""),
        ]);
        let (mut f, _) = fetcher(&s);
        // Without a key the request is refused before anything is sent.
        let e = f
            .get_bytes(
                "https://api.test/data?get=X",
                true,
                Expect::Json,
                "api",
                100,
            )
            .unwrap_err();
        assert!(matches!(e, DataError::NoApiKey));
        assert!(s.requests().is_empty());

        f.set_api_key(Some(ApiKey::new(FAKE).unwrap()));
        let e = f
            .get_bytes(
                "https://api.test/data?get=X",
                true,
                Expect::Json,
                "api",
                100,
            )
            .unwrap_err();
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains(FAKE), "{shown}");
        assert!(shown.contains("key=REDACTED"));
        // The key did reach the transport.
        assert!(s.requests()[0].url.ends_with(&format!("&key={FAKE}")));
    }

    #[test]
    fn small_responses_obey_the_byte_limit() {
        let s = Script::new(vec![ok(200, vec![], b"123456789")]);
        let (mut f, _) = fetcher(&s);
        let e = f
            .get_bytes("https://h.test/f", false, Expect::Data, "small", 8)
            .unwrap_err();
        assert!(matches!(e, DataError::Transport { .. }), "{e}");
        assert!(e.to_string().contains("8-byte limit"), "{e}");
    }

    #[test]
    fn resumed_responses_with_changed_validators_restart() {
        for (tag, old_header, new_header) in [
            ("etag", ("etag", "\"v1\""), ("etag", "\"v2\"")),
            (
                "modified",
                ("last-modified", "Sat, 14 Nov 2026 01:59:59 GMT"),
                ("last-modified", "Sun, 15 Nov 2026 01:59:59 GMT"),
            ),
        ] {
            let dir = crate::session::tests::temp_dir(&format!("resume-validator-{tag}"));
            let dest = dir.join("data.bin");
            let old = data(1000);
            let new = vec![42u8; 1000];
            let script = Script::new(vec![
                broken(
                    200,
                    vec![
                        ("content-length", "1000".into()),
                        ("accept-ranges", "bytes".into()),
                        (old_header.0, old_header.1.into()),
                    ],
                    &old,
                    600,
                ),
                ok(
                    206,
                    vec![
                        ("content-range", "bytes 600-999/1000".into()),
                        (new_header.0, new_header.1.into()),
                    ],
                    &new[600..],
                ),
                ok(
                    200,
                    vec![
                        ("content-length", "1000".into()),
                        (new_header.0, new_header.1.into()),
                    ],
                    &new,
                ),
            ]);
            let (mut f, _) = fetcher(&script);
            let info = f
                .download_resumable("https://h.test/data", Expect::Data, "data", &dest)
                .unwrap();
            assert_eq!(
                std::fs::read(&dest).unwrap(),
                new,
                "must not join different versions"
            );
            assert_eq!(info.sha256, crate::sha256::sha256_hex(&new));
            assert_eq!(script.requests()[1].range, Some((600, None)));
            assert_eq!(script.requests()[2].range, None);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn range_request() {
        let s = Script::new(vec![ok(
            206,
            vec![("content-range", "bytes 10-19/1000".into())],
            b"0123456789",
        )]);
        let (mut f, _) = fetcher(&s);
        let r = f.get_range("https://h.test/f", 10, 19).unwrap().unwrap();
        assert_eq!(r.bytes, b"0123456789");
        assert_eq!(r.total_len, 1000);
        // A server that ignores Range gives None, not an error.
        let s = Script::new(vec![ok(200, vec![], b"whole file")]);
        let (mut f, _) = fetcher(&s);
        assert!(f.get_range("https://h.test/f", 10, 19).unwrap().is_none());
    }

    #[test]
    fn header_parsers() {
        assert_eq!(
            parse_content_range("bytes 0-3000/45827971"),
            Some((0, 3000, Some(45_827_971)))
        );
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_retry_after("120"), Some(Duration::from_secs(120)));
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(parse_retry_after("soon"), None);
    }

    fn broken(
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: &[u8],
        after: usize,
    ) -> Reply {
        Reply::Ok {
            status,
            headers,
            body: body.to_vec(),
            break_after: Some(after),
        }
    }

    fn timeouts(n: usize) -> Vec<Reply> {
        (0..n)
            .map(|_| Reply::Err(TransportErrorKind::Timeout, "timed out".into()))
            .collect()
    }

    /// Run 1 gets 100,000 of 300,000 bytes and then fails on every retry.
    fn interrupted_run(dest: &Path, with_validator: bool) -> Vec<u8> {
        let body = data(300_000);
        let mut headers = vec![
            ("content-length", "300000".to_string()),
            ("accept-ranges", "bytes".to_string()),
        ];
        if with_validator {
            headers.push(("etag", "\"v1\"".to_string()));
        }
        let mut replies = vec![broken(200, headers, &body, 100_000)];
        replies.extend(timeouts(3));
        let s = Script::new(replies);
        let (mut f, _) = fetcher(&s);
        let e = f
            .download_resumable("https://h.test/big.pbf", Expect::Data, "big", dest)
            .unwrap_err();
        assert!(matches!(e, DataError::Transport { .. }), "{e}");
        assert!(!dest.exists());
        body
    }

    #[test]
    fn resumes_an_interrupted_download_in_a_later_run() {
        let dir = crate::session::tests::temp_dir("resume");
        let dest = dir.join("big.pbf");
        let body = interrupted_run(&dest, true);
        assert_eq!(
            std::fs::metadata(suffixed(&dest, ".partial"))
                .unwrap()
                .len(),
            100_000
        );
        let state = std::fs::read_to_string(suffixed(&dest, ".partial.json")).unwrap();
        assert!(state.contains("\"bytes\": 100000"), "{state}");

        // Run 2, a new fetcher: asks for the rest under the saved validator.
        let s = Script::new(vec![ok(
            206,
            vec![
                ("content-range", "bytes 100000-299999/300000".into()),
                ("etag", "\"v1\"".into()),
            ],
            &body[100_000..],
        )]);
        let (mut f, _) = fetcher(&s);
        let info = f
            .download_resumable("https://h.test/big.pbf", Expect::Data, "big", &dest)
            .unwrap();
        let req = &s.requests()[0];
        assert_eq!(req.range, Some((100_000, None)));
        assert_eq!(req.if_range.as_deref(), Some("\"v1\""));
        assert!(info.resumed);
        assert_eq!(info.size, 300_000);
        assert_eq!(info.sha256, crate::sha256::sha256_hex(&body));
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!suffixed(&dest, ".partial").exists());
        assert!(!suffixed(&dest, ".partial.json").exists());
        assert_eq!(f.stats().bytes_received, 200_000, "only the rest was sent");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_changed_file_replaces_the_partial_copy() {
        let dir = crate::session::tests::temp_dir("resume-changed");
        let dest = dir.join("big.pbf");
        interrupted_run(&dest, true);
        // The server's file changed, so If-Range fails and it sends all of it.
        let new_body = data(250_000).into_iter().rev().collect::<Vec<u8>>();
        let s = Script::new(vec![ok(
            200,
            vec![
                ("content-length", "250000".into()),
                ("etag", "\"v2\"".into()),
            ],
            &new_body,
        )]);
        let (mut f, _) = fetcher(&s);
        let info = f
            .download_resumable("https://h.test/big.pbf", Expect::Data, "big", &dest)
            .unwrap();
        assert_eq!(s.requests()[0].range, Some((100_000, None)));
        assert_eq!(info.sha256, crate::sha256::sha256_hex(&new_body));
        assert_eq!(std::fs::read(&dest).unwrap(), new_body);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_partial_copy_without_a_validator_is_discarded() {
        let dir = crate::session::tests::temp_dir("resume-novalidator");
        let dest = dir.join("big.pbf");
        interrupted_run(&dest, false);
        assert!(!suffixed(&dest, ".partial").exists());
        assert!(!suffixed(&dest, ".partial.json").exists());
        // A cancelled run with a validator keeps its bytes for later.
        // Progress is reported every 256 KiB, so the cancel lands after that.
        let body = data(1_000_000);
        let s = Script::new(vec![broken(
            200,
            vec![
                ("content-length", "1000000".into()),
                ("accept-ranges", "bytes".into()),
                ("last-modified", "Sat, 14 Nov 2026 01:59:59 GMT".into()),
            ],
            &body,
            600_000,
        )]);
        let (mut f, _) = fetcher(&s);
        let flag = f.cancel_flag();
        f.set_progress(Some(Box::new(move |p| {
            if p.bytes_done > 50_000 {
                flag.cancel();
            }
        })));
        let e = f
            .download_resumable("https://h.test/big.pbf", Expect::Data, "big", &dest)
            .unwrap_err();
        assert!(matches!(e, DataError::Cancelled), "{e}");
        let state = std::fs::read_to_string(suffixed(&dest, ".partial.json")).unwrap();
        assert!(state.contains("Sat, 14 Nov 2026 01:59:59 GMT"), "{state}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The saved state beside `dest`, if any, and the partial file's length.
    fn saved_state(dest: &Path) -> (Option<PartialState>, Option<u64>) {
        let st = std::fs::read_to_string(suffixed(dest, ".partial.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let len = std::fs::metadata(suffixed(dest, ".partial"))
            .map(|m| m.len())
            .ok();
        (st, len)
    }

    /// One row per progress report: bytes done, the byte count in the saved
    /// state, and the partial file's length, all read during the transfer.
    type StateLog = Arc<Mutex<Vec<(u64, Option<u64>, Option<u64>)>>>;

    fn watch_state(f: &mut Fetcher, dest: &Path) -> StateLog {
        let log = StateLog::default();
        let log2 = log.clone();
        let dest = dest.to_path_buf();
        f.set_progress(Some(Box::new(move |p: &Progress<'_>| {
            let (st, len) = saved_state(&dest);
            log2.lock()
                .unwrap()
                .push((p.bytes_done, st.map(|s| s.bytes), len));
        })));
        log
    }

    fn ranged_headers(len: usize) -> Vec<(&'static str, String)> {
        vec![
            ("content-length", len.to_string()),
            ("accept-ranges", "bytes".to_string()),
            ("etag", "\"v1\"".to_string()),
        ]
    }

    #[test]
    fn saves_resume_state_while_bytes_arrive() {
        let dir = crate::session::tests::temp_dir("resume-checkpoint");
        let body = data(1_000_000);

        // By byte count: a save every 100,000 bytes. Progress comes every
        // 256 KiB, and no failure or cancel happens during the transfer.
        let dest = dir.join("by-bytes.pbf");
        let s = Script::new(vec![ok(200, ranged_headers(body.len()), &body)]);
        let (mut f, _) = fetcher(&s);
        f.checkpoint = CheckpointPolicy {
            bytes: 100_000,
            interval: Duration::from_secs(3600),
        };
        let log = watch_state(&mut f, &dest);
        let info = f
            .download_resumable("https://h.test/big.pbf", Expect::Data, "big", &dest)
            .unwrap();
        let log = log.lock().unwrap().clone();
        assert!(log.len() >= 4, "{log:?}");
        let mut last = 0;
        for &(done, saved, on_disk) in &log {
            let saved = saved.unwrap_or_else(|| panic!("no state at {done} bytes: {log:?}"));
            let on_disk = on_disk.unwrap();
            assert!(saved > last, "the saved count did not advance: {log:?}");
            assert!(saved <= on_disk, "state claims more than the file: {log:?}");
            assert!(done - saved < 100_000 + 64 * 1024, "state too old: {log:?}");
            last = saved;
        }
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(info.sha256, crate::sha256::sha256_hex(&body));
        let (st, len) = saved_state(&dest);
        assert!(st.is_none() && len.is_none(), "leftovers after success");

        // By time: with a zero interval every read is saved at once.
        let dest = dir.join("by-time.pbf");
        let s = Script::new(vec![ok(200, ranged_headers(body.len()), &body)]);
        let (mut f, _) = fetcher(&s);
        f.checkpoint = CheckpointPolicy {
            bytes: u64::MAX,
            interval: Duration::ZERO,
        };
        let log = watch_state(&mut f, &dest);
        f.download_resumable("https://h.test/big.pbf", Expect::Data, "big", &dest)
            .unwrap();
        let log = log.lock().unwrap().clone();
        assert!(log.len() >= 4, "{log:?}");
        for &(done, saved, on_disk) in &log {
            assert_eq!((saved, on_disk), (Some(done), Some(done)), "{log:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Writes a partial file and a state file that claims `claimed` bytes.
    fn put_partial(dest: &Path, url: &str, bytes: Option<&[u8]>, claimed: u64) {
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        if let Some(b) = bytes {
            std::fs::write(suffixed(dest, ".partial"), b).unwrap();
        }
        let st = PartialState {
            url: url.to_string(),
            resume_url: url.to_string(),
            validator: "\"v1\"".to_string(),
            bytes: claimed,
        };
        write_state(&suffixed(dest, ".partial.json"), &st).unwrap();
    }

    #[test]
    fn a_state_that_does_not_fit_its_partial_file_is_handled_safely() {
        const URL: &str = "https://h.test/big.pbf";
        let dir = crate::session::tests::temp_dir("resume-mismatch");
        let body = data(300_000);
        let rest_from = |start: usize| {
            ok(
                206,
                vec![
                    (
                        "content-range",
                        format!("bytes {start}-{}/{}", body.len() - 1, body.len()),
                    ),
                    ("accept-ranges", "bytes".into()),
                    ("etag", "\"v1\"".into()),
                ],
                &body[start..],
            )
        };
        let whole = || ok(200, ranged_headers(body.len()), &body);
        // The wrong bytes run past the end of the real file, so a partial
        // file that was not cut would finish too long.
        let mut garbage_tail = body[..40_000].to_vec();
        garbage_tail.extend(std::iter::repeat_n(0xFF, 300_000));

        /// Name, partial bytes on disk, claimed count, state URL, reply, and
        /// the `Range` the run must send.
        type Case<'a> = (
            &'a str,
            Option<&'a [u8]>,
            u64,
            &'a str,
            Reply,
            Option<(u64, Option<u64>)>,
        );
        let cases: Vec<Case<'_>> = vec![
            // The state claims more than the file holds: resume from the file's length.
            (
                "claims-more",
                Some(&body[..50_000]),
                100_000,
                URL,
                rest_from(50_000),
                Some((50_000, None)),
            ),
            // The file holds more than the state claims, and the extra bytes
            // are wrong: they are cut off before resuming.
            (
                "holds-more",
                Some(&garbage_tail),
                40_000,
                URL,
                rest_from(40_000),
                Some((40_000, None)),
            ),
            // The partial file is gone: start over.
            ("no-partial", None, 100_000, URL, whole(), None),
            // The state belongs to another URL: start over.
            (
                "other-url",
                Some(&body[..50_000]),
                50_000,
                "https://h.test/other.pbf",
                whole(),
                None,
            ),
        ];
        for (name, bytes, claimed, state_url, reply, want_range) in cases {
            let dest = dir.join(format!("{name}.pbf"));
            put_partial(&dest, state_url, bytes, claimed);
            let s = Script::new(vec![reply]);
            let (mut f, _) = fetcher(&s);
            let info = f
                .download_resumable(URL, Expect::Data, "big", &dest)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(s.requests()[0].range, want_range, "{name}");
            assert_eq!(info.resumed, want_range.is_some(), "{name}");
            assert!(std::fs::read(&dest).unwrap() == body, "{name}: wrong bytes");
            assert_eq!(info.sha256, crate::sha256::sha256_hex(&body), "{name}");
            let (st, len) = saved_state(&dest);
            assert!(st.is_none() && len.is_none(), "{name}: leftovers");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    // The kill test. A local server on 127.0.0.1 sends a 6 MiB file slowly; a
    // child process (this test executable, running the helper test below)
    // downloads it and is killed partway; this process then finishes it.

    const KILL_CHILD_TEST: &str = "fetch::tests::kill_test_child_downloader";
    const KILL_CHILD_URL: &str = "TM_DATA_KILL_TEST_URL";
    const KILL_CHILD_DEST: &str = "TM_DATA_KILL_TEST_DEST";
    const KILL_BODY_LEN: usize = 6 * 1024 * 1024;
    /// The child is killed once its partial file holds this many bytes.
    const KILL_AT: u64 = 3 * 1024 * 1024;
    /// 32 KiB every 25 ms is at most about 1.3 MB/s, so the whole file takes
    /// about 5 seconds and the kill lands near 2.5 seconds.
    const KILL_CHUNK: usize = 32 * 1024;
    const KILL_PAUSE: Duration = Duration::from_millis(25);
    const KILL_ETAG: &str = "\"kill-test-v1\"";
    const PROXY_VARS: [&str; 6] = [
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
    ];

    /// Bytes with no short period, so an offset error cannot hide.
    fn kill_body() -> Vec<u8> {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        (0..KILL_BODY_LEN)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    /// Starts the local server. Returns its URL and the start of the `Range`
    /// in each request it received (`None` for a request without one).
    fn serve_slowly(body: Arc<Vec<u8>>) -> (String, Arc<Mutex<Vec<Option<u64>>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<Option<u64>>>> = Arc::default();
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let body = body.clone();
                let seen = seen2.clone();
                std::thread::spawn(move || {
                    let _ = serve_one(conn, &body, &seen);
                });
            }
        });
        (format!("http://127.0.0.1:{port}/extract.osm.pbf"), seen)
    }

    /// Answers one request: 206 for `Range: bytes=N-` when `If-Range` is
    /// absent or matches the ETag, otherwise 200 with the whole file.
    fn serve_one(
        mut conn: std::net::TcpStream,
        body: &[u8],
        seen: &Mutex<Vec<Option<u64>>>,
    ) -> io::Result<()> {
        conn.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if conn.read(&mut byte)? == 0 || head.len() > 16 * 1024 {
                return Ok(());
            }
            head.push(byte[0]);
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let mut range = None;
        let mut if_range = None;
        for line in text.split("\r\n").skip(1) {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let v = v.trim();
            if k.trim().eq_ignore_ascii_case("range") {
                range = v
                    .strip_prefix("bytes=")
                    .and_then(|r| r.strip_suffix('-'))
                    .and_then(|s| s.parse::<u64>().ok());
            } else if k.trim().eq_ignore_ascii_case("if-range") {
                if_range = Some(v.to_string());
            }
        }
        seen.lock().unwrap().push(range);
        let len = body.len() as u64;
        let start =
            range.filter(|&s| s < len && if_range.as_deref().is_none_or(|v| v == KILL_ETAG));
        let (status, extra, from) = match start {
            Some(s) => (
                "206 Partial Content",
                format!("Content-Range: bytes {s}-{}/{len}\r\n", len - 1),
                s,
            ),
            None => ("200 OK", String::new(), 0),
        };
        let header = format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nAccept-Ranges: bytes\r\n\
             ETag: {KILL_ETAG}\r\nContent-Type: application/octet-stream\r\n\
             Connection: close\r\n\r\n",
            len - from
        );
        conn.write_all(header.as_bytes())?;
        for chunk in body[from as usize..].chunks(KILL_CHUNK) {
            conn.write_all(chunk)?;
            std::thread::sleep(KILL_PAUSE);
        }
        conn.flush()
    }

    fn real_fetcher() -> Fetcher {
        Fetcher::new(
            Box::new(crate::http::UreqTransport::new(
                &crate::http::HttpConfig::default(),
            )),
            RetryPolicy::default(),
        )
    }

    /// Run by `a_killed_download_continues_in_a_later_run` in a child
    /// process. Without its environment variables it does nothing.
    #[test]
    #[ignore = "a child process of a_killed_download_continues_in_a_later_run"]
    fn kill_test_child_downloader() {
        let (Some(url), Some(dest)) = (
            std::env::var_os(KILL_CHILD_URL),
            std::env::var_os(KILL_CHILD_DEST),
        ) else {
            return;
        };
        let _ = real_fetcher().download_resumable(
            &url.to_string_lossy(),
            Expect::Data,
            "extract",
            Path::new(&dest),
        );
    }

    #[test]
    fn a_killed_download_continues_in_a_later_run() {
        // Every request must stay on this machine. The real transport reads
        // proxy settings from the environment, so refuse to run when a proxy
        // would carry requests for 127.0.0.1.
        let proxied = PROXY_VARS
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
        let bypassed = ["NO_PROXY", "no_proxy"].iter().any(|k| {
            std::env::var(k)
                .is_ok_and(|v| v.split(',').any(|h| matches!(h.trim(), "127.0.0.1" | "*")))
        });
        assert!(
            !proxied || bypassed,
            "a proxy is set; add 127.0.0.1 to NO_PROXY so this test stays on this machine"
        );

        let body = Arc::new(kill_body());
        let (url, seen) = serve_slowly(body.clone());
        let dir = crate::session::tests::temp_dir("resume-kill");
        let dest = dir.join("extract.osm.pbf");
        let partial = suffixed(&dest, ".partial");

        // Run 1: a child process downloads until it is killed, as Task
        // Manager would end it, with no chance to save anything on the way out.
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            KILL_CHILD_TEST,
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(KILL_CHILD_URL, &url)
        .env(KILL_CHILD_DEST, &dest)
        .env("NO_PROXY", "127.0.0.1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        for k in PROXY_VARS {
            cmd.env_remove(k);
        }
        let mut child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("the child downloader exited before it was killed ({status})");
            }
            let len = std::fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
            if len >= KILL_AT {
                break;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("the child downloader did not reach {KILL_AT} bytes in 60 seconds");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let (st, on_disk) = saved_state(&dest);
        let saved = st.map(|s| s.bytes);
        let on_disk = on_disk.unwrap();
        eprintln!("killed with {on_disk} bytes in the partial file; saved state: {saved:?} bytes");
        let run1_requests = seen.lock().unwrap().len();

        // Run 2, in this process, with the real transport.
        let mut f = real_fetcher();
        let info = f
            .download_resumable(&url, Expect::Data, "extract", &dest)
            .unwrap();
        let run2 = seen.lock().unwrap()[run1_requests..].to_vec();
        let start = run2.first().copied().flatten();
        eprintln!("the second run asked for {run2:?}");
        assert!(
            start.is_some_and(|s| s > 0),
            "the second run did not resume: requests {run2:?}, saved state {saved:?}, \
             partial file {on_disk} bytes"
        );
        assert_eq!(start, saved.map(|b| b.min(on_disk)));
        assert!(info.resumed);
        assert_eq!(info.size, KILL_BODY_LEN as u64);
        assert!(
            std::fs::read(&dest).unwrap() == *body,
            "the finished file differs from the served file"
        );
        assert_eq!(info.sha256, crate::sha256::sha256_hex(&body));
        let (st, len) = saved_state(&dest);
        assert!(st.is_none() && len.is_none(), "leftovers after success");
        std::fs::remove_dir_all(&dir).ok();
    }
}

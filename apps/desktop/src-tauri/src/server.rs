//! Browser mode: a small HTTP/1.1 server on the standard library that
//! serves the front end and the same commands the desktop window uses.
//!
//! - It listens on 127.0.0.1, and also on [::1] when that address is free
//!   on the same port.
//! - It answers only requests whose `Host` is `127.0.0.1:<port>`, which
//!   blocks DNS-rebinding pages. `localhost:<port>` and `[::1]:<port>` are
//!   accepted only while this process holds [::1]:<port>, because on Windows
//!   `localhost` resolves to ::1 first and another program could hold it.
//! - `POST /api/<command>` needs `Content-Type: application/json`, the
//!   session key in an `X-TM-Token` header, and, when the browser sends an
//!   `Origin`, one of the local origins. A page on another site cannot send
//!   that request without a CORS preflight, which this server never
//!   approves. The key is a per-run random value carried in the address the
//!   app prints (`?session=<key>`), so another user on a shared Remote
//!   Desktop host, who can reach the same loopback port, cannot run commands.
//! - Page files need no key. Their paths may hold only ASCII letters,
//!   digits, `.`, `_`, and `-` in each segment, after percent-decoding.
//! - Each connection runs on its own thread with a total deadline for the
//!   request and for the response, and at most [`Limits::max_connections`]
//!   run at once; more are answered 503 at once. An idle or slow connection
//!   therefore cannot delay another request.
//! - A command that panics is answered 500 with a JSON error; the server
//!   keeps running.
//! - One request per connection (`Connection: close`). Commands return at
//!   once; long tasks run on their own threads.

use std::any::Any;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::BuildHasher;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Largest request head and body accepted.
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
/// The one command with a larger body: a map image the page drew, as base64
/// (see `api::runs`). A 24 MB image is 32 MB of base64.
const IMAGE_COMMAND_PATH: &str = "/api/run_export_image";
const MAX_IMAGE_BODY: usize = 33 * 1024 * 1024;

/// Largest body accepted at a path.
fn max_body(path: &str) -> usize {
    if path == IMAGE_COMMAND_PATH {
        MAX_IMAGE_BODY
    } else {
        MAX_BODY
    }
}

/// The request header that carries the session key (header names are
/// compared in lowercase).
pub const TOKEN_HEADER: &str = "x-tm-token";

/// After the response, how long the server keeps reading what the client
/// still sends before it closes, and how much it reads. Closing a socket
/// with unread data makes Windows reset the connection, which can discard
/// the response before the client reads it.
const LINGER: Duration = Duration::from_millis(250);
const LINGER_BYTES: usize = 64 * 1024;

/// Content security policy for pages served in browser mode.
pub const BROWSER_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
     img-src 'self' data: blob:; font-src 'self'; worker-src 'self' blob:; connect-src 'self'; \
     object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Time and connection limits.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Time from accepting a connection to the end of the request body.
    pub read_deadline: Duration,
    /// Time allowed to write the whole response.
    pub write_deadline: Duration,
    /// Connections handled at once; more are answered 503.
    pub max_connections: usize,
}

impl Limits {
    /// A request from the page on loopback arrives in milliseconds, so five
    /// seconds is generous for it and drops an idle or dripping socket
    /// quickly. Thirty seconds covers writing the largest page file (the map
    /// library, about 1 MB) to a busy browser. A browser opens at most six
    /// connections per host; 32 leaves room for several tabs and for
    /// connections that are being closed.
    pub const DEFAULT: Limits = Limits {
        read_deadline: Duration::from_secs(5),
        write_deadline: Duration::from_secs(30),
        max_connections: 32,
    };
}

/// What requests are checked against.
#[derive(Clone, Debug)]
pub struct Site {
    pub port: u16,
    /// The session key every command must carry.
    pub token: String,
    /// True while this process also holds `[::1]:<port>`.
    pub ipv6: bool,
}

impl Site {
    /// `Host` values this server answers to.
    fn hosts(&self) -> Vec<String> {
        let p = self.port;
        let mut h = vec![format!("127.0.0.1:{p}")];
        if self.ipv6 {
            h.push(format!("[::1]:{p}"));
            h.push(format!("localhost:{p}"));
        }
        h
    }
}

/// Where page files come from: the app's embedded front end, or a map in tests.
pub trait AssetSource: Send + Sync {
    /// Bytes and MIME type for a path such as `index.html` or `assets/x.js`.
    fn asset(&self, path: &str) -> Option<(Vec<u8>, String)>;
}

/// Runs commands: the app state in the program, a stub in tests.
pub trait Commands: Send + Sync {
    fn call(&self, cmd: &str, args: &Value) -> Result<Value, String>;
}

/// Serves only listed paths, so a source that answers an unknown path with
/// the start page (Tauri's embedded front end does) still gives 404.
pub struct KnownAssets<S> {
    source: S,
    known: BTreeSet<String>,
    index: Option<Vec<u8>>,
}

impl<S: AssetSource> KnownAssets<S> {
    /// `known` lists every page file without a leading slash. When it is
    /// empty (a development build, where Tauri reads `dist/` from disk and
    /// has no list), any path the source has is served, except that a path
    /// other than `index.html` whose bytes equal the start page counts as
    /// missing.
    pub fn new(source: S, known: impl IntoIterator<Item = String>) -> Self {
        let known: BTreeSet<String> = known.into_iter().collect();
        let index = if known.is_empty() {
            source.asset("index.html").map(|(b, _)| b)
        } else {
            None
        };
        Self {
            source,
            known,
            index,
        }
    }
}

impl<S: AssetSource> AssetSource for KnownAssets<S> {
    fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
        if !self.known.is_empty() && !self.known.contains(path) {
            return None;
        }
        let found = self.source.asset(path)?;
        if path != "index.html" && self.index.as_deref() == Some(found.0.as_slice()) {
            return None;
        }
        Some(found)
    }
}

/// A parsed request.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub method: String,
    pub path: String,
    /// Header names in lowercase.
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// A response to write.
#[derive(Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        421 => "Misdirected Request",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn text(status: u16, msg: &str) -> Response {
    Response {
        status,
        content_type: "text/plain; charset=utf-8".into(),
        body: msg.as_bytes().to_vec(),
    }
}

fn json_response(status: u16, v: &Value) -> Response {
    Response {
        status,
        content_type: "application/json".into(),
        body: serde_json::to_vec(v).unwrap_or_default(),
    }
}

/// A new session key: 64 hex digits.
///
/// Why it cannot be guessed: each new thread seeds the keys of
/// `RandomState` with 128 bits from the operating system's random number
/// generator (`ProcessPrng` on Windows; std's `hashmap_random_keys`), and
/// hashing a known value with SipHash under secret keys gives output that
/// cannot be predicted without the keys. Two fresh threads contribute 256
/// bits of OS randomness. The time and process ID are mixed in only so that
/// two runs never share a key even if the OS source failed. SHA-256
/// condenses it all into the key.
pub fn new_token() -> String {
    fn draw() -> [u64; 2] {
        // Two RandomStates on one thread share k1 and differ in k0 by one,
        // so the two outputs differ but both depend on the thread's keys.
        [
            RandomState::new().hash_one(0x746d_u64),
            RandomState::new().hash_one(0x746d_u64),
        ]
    }
    let mut seed = Vec::with_capacity(64);
    for _ in 0..2 {
        let words = std::thread::Builder::new()
            .spawn(draw)
            .ok()
            .and_then(|t| t.join().ok())
            .unwrap_or_else(draw);
        for w in words {
            seed.extend_from_slice(&w.to_le_bytes());
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    seed.extend_from_slice(&nanos.to_le_bytes());
    seed.extend_from_slice(&std::process::id().to_le_bytes());
    tm_data::sha256::sha256_hex(&seed)
}

/// Compares two keys in time that depends only on their lengths.
fn same_key(given: &[u8], expected: &[u8]) -> bool {
    if given.len() != expected.len() {
        return false;
    }
    let diff = given
        .iter()
        .zip(expected)
        .fold(0u8, |acc, (a, b)| std::hint::black_box(acc | (a ^ b)));
    diff == 0
}

/// The text of a panic, when the panic carried one.
pub fn panic_text(payload: &(dyn Any + Send)) -> Option<String> {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
}

/// The error a planner sees when a command panicked.
pub fn panic_error(cmd: &str, payload: &(dyn Any + Send)) -> String {
    match panic_text(payload) {
        Some(t) => format!(
            "The {cmd} command stopped because of an internal error: {t}. \
             The app is still running. Try again, and report the error if it repeats."
        ),
        None => format!(
            "The {cmd} command stopped because of an internal error. \
             The app is still running. Try again, and report the error if it repeats."
        ),
    }
}

fn io_status(e: &io::Error) -> u16 {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => 408,
        _ => 400,
    }
}

/// Reads one request. Errors carry the status to answer with.
pub fn read_request(stream: &mut impl Read) -> Result<Request, (u16, String)> {
    let mut r = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = r
            .by_ref()
            .take((MAX_HEAD + 1 - head.len().min(MAX_HEAD)) as u64)
            .read_until(b'\n', &mut line)
            .map_err(|e| (io_status(&e), format!("could not read the request: {e}")))?;
        if n == 0 {
            return Err((400, "the connection closed before the request ended".into()));
        }
        head.extend_from_slice(&line);
        if head.len() > MAX_HEAD {
            return Err((413, "the request head is too large".into()));
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }
    let head =
        String::from_utf8(head).map_err(|_| (400, "the request head is not UTF-8".to_string()))?;
    let mut lines = head.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let (method, target, version) = (
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
    );
    if method.is_empty() || !target.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err((400, "malformed request line".into()));
    }
    let mut headers = BTreeMap::new();
    for l in lines {
        if l.is_empty() {
            continue;
        }
        let (k, v) = l
            .split_once(':')
            .ok_or_else(|| (400, format!("malformed header line {l:?}")))?;
        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
    }
    if headers.contains_key("transfer-encoding") {
        return Err((400, "chunked request bodies are not supported".into()));
    }
    let len: usize = match headers.get("content-length") {
        Some(v) => v
            .parse()
            .map_err(|_| (400, "bad Content-Length".to_string()))?,
        None => 0,
    };
    let path = target.split(['?', '#']).next().unwrap_or("/").to_string();
    if len > max_body(&path) {
        return Err((413, "the request body is too large".into()));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).map_err(|e| {
        (
            io_status(&e),
            format!("could not read the request body: {e}"),
        )
    })?;
    Ok(Request {
        method: method.to_string(),
        path,
        headers,
        body,
    })
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` escapes; `None` for a broken escape.
fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hi = hex_value(*b.get(i + 1)?)?;
            let lo = hex_value(*b.get(i + 2)?)?;
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Windows device names, which open a device instead of a file whatever
/// the folder or extension.
fn is_device_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

/// The page file a request path names, or `None` when the path is not
/// allowed. After percent-decoding, every segment must be ASCII letters,
/// digits, `.`, `_`, and `-`, must not start or end with a dot (which rules
/// out `.` and `..`), and must not be a Windows device name. Only the root
/// may be empty. `:` and `\` are therefore never passed on, so a drive
/// prefix such as `C:` cannot replace the folder the files come from.
pub fn asset_path(raw: &str) -> Option<String> {
    let decoded = String::from_utf8(percent_decode(raw)?).ok()?;
    let rest = decoded.strip_prefix('/')?;
    if rest.is_empty() {
        return Some("index.html".into());
    }
    for seg in rest.split('/') {
        let allowed = !seg.is_empty()
            && !seg.starts_with('.')
            && !seg.ends_with('.')
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && !is_device_name(seg);
        if !allowed {
            return None;
        }
    }
    Some(rest.to_string())
}

/// Answers one request.
pub fn handle(
    req: &Request,
    site: &Site,
    assets: &dyn AssetSource,
    cmds: &dyn Commands,
) -> Response {
    let hosts = site.hosts();
    match req.headers.get("host") {
        Some(h) if hosts.iter().any(|x| x.eq_ignore_ascii_case(h)) => {}
        _ => {
            return text(
                421,
                &format!(
                    "This app answers only at http://127.0.0.1:{}/. \
                     Open the address the app printed when it started.",
                    site.port
                ),
            );
        }
    }
    if let Some(cmd) = req.path.strip_prefix("/api/") {
        if req.method != "POST" {
            return text(405, "commands are sent with POST");
        }
        if let Some(origin) = req.headers.get("origin")
            && !hosts
                .iter()
                .any(|h| origin.eq_ignore_ascii_case(&format!("http://{h}")))
        {
            return text(403, "requests from other sites are refused");
        }
        let json_type = req
            .headers
            .get("content-type")
            .is_some_and(|t| t.to_ascii_lowercase().starts_with("application/json"));
        if !json_type {
            return text(415, "commands need Content-Type: application/json");
        }
        let key_ok = req
            .headers
            .get(TOKEN_HEADER)
            .is_some_and(|k| same_key(k.as_bytes(), site.token.as_bytes()));
        if !key_ok {
            return text(
                401,
                "This request does not carry the session key. \
                 Open the address the app printed when it started.",
            );
        }
        if cmd.is_empty() || !cmd.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return text(404, "no such command");
        }
        let args: Value = if req.body.iter().all(u8::is_ascii_whitespace) {
            Value::Object(Default::default())
        } else {
            match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(e) => {
                    return json_response(
                        400,
                        &serde_json::json!({ "error": format!("the body is not JSON: {e}") }),
                    );
                }
            }
        };
        return match catch_unwind(AssertUnwindSafe(|| cmds.call(cmd, &args))) {
            Ok(Ok(v)) => json_response(200, &v),
            Ok(Err(e)) => json_response(400, &serde_json::json!({ "error": e })),
            Err(p) => json_response(
                500,
                &serde_json::json!({ "error": panic_error(cmd, p.as_ref()) }),
            ),
        };
    }
    if req.method != "GET" && req.method != "HEAD" {
        return text(405, "only GET for pages");
    }
    let Some(path) = asset_path(&req.path) else {
        return text(404, "not found");
    };
    match assets.asset(&path) {
        Some((body, content_type)) => Response {
            status: 200,
            content_type,
            body,
        },
        None => text(404, "not found"),
    }
}

/// Writes a response with security headers.
pub fn write_response(
    out: &mut impl Write,
    resp: &Response,
    head_only: bool,
) -> std::io::Result<()> {
    let mut h = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n",
        resp.status,
        reason(resp.status),
        resp.content_type,
        resp.body.len()
    );
    if resp.content_type.starts_with("text/html") {
        h.push_str(&format!("Content-Security-Policy: {BROWSER_CSP}\r\n"));
    }
    h.push_str("\r\n");
    out.write_all(h.as_bytes())?;
    if !head_only {
        out.write_all(&resp.body)?;
    }
    out.flush()
}

fn time_left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the time allowed for this request ran out",
        ))
    } else {
        Ok(left)
    }
}

/// Reads from a socket until a fixed deadline: each read waits only for
/// the time left, so a sender that drips bytes cannot extend it.
struct DeadlineReader<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream
            .set_read_timeout(Some(time_left(self.deadline)?))?;
        let mut s = self.stream;
        s.read(buf)
    }
}

/// Writes to a socket until a fixed deadline.
struct DeadlineWriter<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Write for DeadlineWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream
            .set_write_timeout(Some(time_left(self.deadline)?))?;
        let mut s = self.stream;
        s.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut s = self.stream;
        s.flush()
    }
}

/// Everything the connection threads share.
struct Shared {
    site: Site,
    limits: Limits,
    assets: Arc<dyn AssetSource>,
    cmds: Arc<dyn Commands>,
    open: Arc<AtomicUsize>,
}

/// One open connection; frees its place when dropped, also during a panic.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Ends a connection after the response: sends end-of-stream, then reads
/// what the client still sends for a short time, so that closing does not
/// reset the connection before the client has read the response.
fn finish(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let until = Instant::now() + LINGER;
    let mut buf = [0u8; 4096];
    let mut read = 0;
    while read < LINGER_BYTES {
        let Ok(left) = time_left(until) else { break };
        if stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        let mut s = stream;
        match s.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => read += n,
        }
    }
}

fn serve_connection(stream: TcpStream, accepted: Instant, sh: &Shared) {
    let _ = stream.set_nodelay(true);
    let mut reader = DeadlineReader {
        stream: &stream,
        deadline: accepted + sh.limits.read_deadline,
    };
    let (resp, head_only) = match read_request(&mut reader) {
        Ok(req) => {
            let resp = catch_unwind(AssertUnwindSafe(|| {
                handle(&req, &sh.site, &*sh.assets, &*sh.cmds)
            }))
            .unwrap_or_else(|_| text(500, "the app could not answer this request"));
            (resp, req.method == "HEAD")
        }
        Err((status, msg)) => (text(status, &msg), false),
    };
    let mut writer = DeadlineWriter {
        stream: &stream,
        deadline: Instant::now() + sh.limits.write_deadline,
    };
    let _ = write_response(&mut writer, &resp, head_only);
    finish(&stream);
}

/// Answers 503 without blocking the accept loop: the socket is put in
/// non-blocking mode, what has arrived is read, and the short answer fits in
/// the socket's send buffer.
fn refuse(stream: TcpStream) {
    let _ = stream.set_nonblocking(true);
    let mut buf = [0u8; 4096];
    let mut s = &stream;
    let _ = s.read(&mut buf);
    let resp = text(
        503,
        "The app is busy with other connections. Try again in a few seconds.",
    );
    let _ = write_response(&mut s, &resp, false);
    let _ = stream.shutdown(Shutdown::Write);
}

fn accept_loop(listener: TcpListener, sh: Arc<Shared>) {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(_) => {
                // For example, out of sockets. Do not spin.
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let accepted = Instant::now();
        if sh.open.fetch_add(1, Ordering::SeqCst) >= sh.limits.max_connections {
            sh.open.fetch_sub(1, Ordering::SeqCst);
            refuse(stream);
            continue;
        }
        let slot = Slot(sh.open.clone());
        let shared = sh.clone();
        // If the thread cannot start, the closure is dropped, which closes
        // the socket and frees the slot.
        let _ = std::thread::Builder::new()
            .name("browser-mode connection".into())
            .spawn(move || {
                let _slot = slot;
                serve_connection(stream, accepted, &shared);
            });
    }
}

/// The sockets browser mode listens on.
pub struct Listeners {
    pub v4: TcpListener,
    /// `[::1]` on the same port, when it was free.
    pub v6: Option<TcpListener>,
}

impl Listeners {
    pub fn port(&self) -> u16 {
        self.v4.local_addr().map(|a| a.port()).unwrap_or(0)
    }
}

/// Binds 127.0.0.1 on `port` (0 picks a free port), then tries `[::1]` on
/// the same port. With `port` 0, a few ports are tried to get both.
pub fn bind(port: u16) -> io::Result<Listeners> {
    let attempts = if port == 0 { 8 } else { 1 };
    let mut last = None;
    for _ in 0..attempts {
        let v4 = TcpListener::bind(("127.0.0.1", port))?;
        let p = v4.local_addr()?.port();
        match TcpListener::bind(("::1", p)) {
            Ok(v6) => {
                return Ok(Listeners { v4, v6: Some(v6) });
            }
            Err(_) => last = Some(v4),
        }
    }
    let v4 = match last {
        Some(v4) => v4,
        None => TcpListener::bind(("127.0.0.1", port))?,
    };
    Ok(Listeners { v4, v6: None })
}

/// Serves until the process ends.
pub fn run(
    listeners: Listeners,
    token: String,
    limits: Limits,
    assets: Arc<dyn AssetSource>,
    cmds: Arc<dyn Commands>,
) -> io::Result<()> {
    let Listeners { v4, v6 } = listeners;
    let shared = Arc::new(Shared {
        site: Site {
            port: v4.local_addr()?.port(),
            token,
            ipv6: v6.is_some(),
        },
        limits,
        assets,
        cmds,
        open: Arc::default(),
    });
    if let Some(v6) = v6 {
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("browser-mode [::1]".into())
            .spawn(move || accept_loop(v6, sh))?;
    }
    accept_loop(v4, shared);
    Ok(())
}

/// MIME type by file extension, for assets that do not carry one.
pub fn mime_for(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: &str = "0123456789abcdef0123456789abcdef";

    /// Only the start page, like a front end with one file.
    struct Files;
    impl AssetSource for Files {
        fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
            (path == "index.html").then(|| (b"<html></html>".to_vec(), mime_for(path).to_string()))
        }
    }
    /// Returns a file for any path, like Tauri reading `dist/` from disk:
    /// only the path check stands between a request and the disk.
    struct Anything;
    impl AssetSource for Anything {
        fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
            Some((path.as_bytes().to_vec(), mime_for(path).to_string()))
        }
    }
    /// Like Tauri's embedded front end: an unknown path gets the start page.
    struct FallsBack;
    impl AssetSource for FallsBack {
        fn asset(&self, path: &str) -> Option<(Vec<u8>, String)> {
            if path == "assets/a.js" {
                return Some((b"js".to_vec(), mime_for(path).to_string()));
            }
            Some((
                b"<html>start</html>".to_vec(),
                mime_for("index.html").into(),
            ))
        }
    }
    struct Echo;
    impl Commands for Echo {
        fn call(&self, cmd: &str, args: &Value) -> Result<Value, String> {
            match cmd {
                "fail" => Err("it failed".into()),
                "boom" => panic!("the test command panicked"),
                _ => Ok(json!({ "cmd": cmd, "args": args })),
            }
        }
    }

    fn site(ipv6: bool) -> Site {
        Site {
            port: 4321,
            token: KEY.into(),
            ipv6,
        }
    }

    fn req(raw: &str) -> Result<Request, (u16, String)> {
        read_request(&mut raw.as_bytes())
    }

    fn call(raw: &str) -> Response {
        handle(&req(raw).unwrap(), &site(true), &Files, &Echo)
    }

    fn get_with(assets: &dyn AssetSource, path: &str) -> u16 {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:4321\r\n\r\n");
        handle(&req(&raw).unwrap(), &site(false), assets, &Echo).status
    }

    #[test]
    fn parses_requests_and_limits() {
        let r = req("POST /api/x?y=1 HTTP/1.1\r\nHost: a\r\nContent-Length: 2\r\n\r\n{}").unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, "/api/x");
        assert_eq!(r.headers["host"], "a");
        assert_eq!(r.body, b"{}");
        assert_eq!(req("garbage\r\n\r\n").unwrap_err().0, 400);
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD));
        assert_eq!(req(&big).unwrap_err().0, 413);
        let huge = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY + 1
        );
        assert_eq!(req(&huge).unwrap_err().0, 413);
        // Only the map image command may send more, and it has its own cap.
        let image = |len: usize| {
            format!(
                "POST {IMAGE_COMMAND_PATH} HTTP/1.1
Content-Length: {len}

"
            )
        };
        // The body is missing, so a length that is allowed fails as cut short.
        assert_eq!(req(&image(MAX_BODY + 1)).unwrap_err().0, 400);
        assert_eq!(req(&image(MAX_IMAGE_BODY + 1)).unwrap_err().0, 413);
        assert_eq!(
            req("GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap_err()
                .0,
            400
        );
    }

    #[test]
    fn serves_pages_and_commands_to_local_origins_only() {
        let ok = call("GET / HTTP/1.1\r\nHost: 127.0.0.1:4321\r\n\r\n");
        assert_eq!(ok.status, 200);
        assert!(ok.content_type.starts_with("text/html"));
        assert_eq!(
            call("GET /nope.js HTTP/1.1\r\nHost: localhost:4321\r\n\r\n").status,
            404
        );
        assert_eq!(
            call("GET /../x HTTP/1.1\r\nHost: localhost:4321\r\n\r\n").status,
            404
        );
        // DNS rebinding: a foreign Host header is refused.
        assert_eq!(
            call("GET / HTTP/1.1\r\nHost: evil.test:4321\r\n\r\n").status,
            421
        );
        assert_eq!(
            call("GET / HTTP/1.1\r\nHost: 127.0.0.1:9999\r\n\r\n").status,
            421
        );

        let body = r#"{"text":"chitt"}"#;
        let good = format!(
            "POST /api/picker_search HTTP/1.1\r\nHost: 127.0.0.1:4321\r\nOrigin: http://127.0.0.1:4321\r\nContent-Type: application/json\r\nX-TM-Token: {KEY}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let r = call(&good);
        assert_eq!(r.status, 200);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["cmd"], "picker_search");
        assert_eq!(v["args"]["text"], "chitt");

        // Another site's page, a form post, a GET, a bad name, a failure.
        let cross = good.replace("Origin: http://127.0.0.1:4321", "Origin: https://evil.test");
        assert_eq!(call(&cross).status, 403);
        let form = good.replace("application/json", "text/plain");
        assert_eq!(call(&form).status, 415);
        assert_eq!(
            call("GET /api/app_info HTTP/1.1\r\nHost: 127.0.0.1:4321\r\n\r\n").status,
            405
        );
        let weird = good.replace("/api/picker_search", "/api/Bad-Name");
        assert_eq!(call(&weird).status, 404);
        let fail = good.replace("/api/picker_search", "/api/fail");
        let r = call(&fail);
        assert_eq!(r.status, 400);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["error"], "it failed");
        // An empty body is an empty argument object.
        let empty = format!(
            "POST /api/app_info HTTP/1.1\r\nHost: localhost:4321\r\nContent-Type: application/json\r\nX-TM-Token: {KEY}\r\n\r\n"
        );
        let v: Value = serde_json::from_slice(&call(&empty).body).unwrap();
        assert_eq!(v["args"], json!({}));
    }

    #[test]
    fn commands_need_the_session_key_and_pages_do_not() {
        let with = |key: Option<&str>| {
            let header = key
                .map(|k| format!("X-TM-Token: {k}\r\n"))
                .unwrap_or_default();
            call(&format!(
                "POST /api/app_info HTTP/1.1\r\nHost: 127.0.0.1:4321\r\nContent-Type: application/json\r\n{header}Content-Length: 2\r\n\r\n{{}}"
            ))
        };
        let missing = with(None);
        assert_eq!(missing.status, 401);
        assert!(missing.content_type.starts_with("text/plain"));
        assert_eq!(with(Some("0123456789abcdef0123456789abcdee")).status, 401);
        assert_eq!(with(Some(&KEY[..31])).status, 401);
        assert_eq!(with(Some("")).status, 401);
        assert_eq!(with(Some(KEY)).status, 200);
        // A page file needs no key.
        assert_eq!(
            call("GET /index.html HTTP/1.1\r\nHost: 127.0.0.1:4321\r\n\r\n").status,
            200
        );
        assert!(same_key(b"abc", b"abc"));
        assert!(!same_key(b"abc", b"abd"));
        assert!(!same_key(b"abc", b"abcd"));
    }

    #[test]
    fn new_tokens_are_long_hex_and_differ() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn page_paths_are_checked_after_decoding() {
        for bad in [
            "/C:state/settings.json",
            "/C%3Astate/settings.json",
            "/c%3astate/settings.json",
            "/..",
            "/../x",
            "/%2e%2e/x",
            "/%2E%2E/x",
            "/assets/%2e%2e/%2e%2e/x",
            "/a\\b",
            "/a%5Cb",
            "/a%5cb",
            "/./index.html",
            "/assets/",
            "//x",
            "/x.",
            "/CON",
            "/nul.txt",
            "/assets/com1.js",
            "/%ZZ",
            "/%2",
            "/%00x",
            "/a%20b",
            "/%C3%A9",
        ] {
            assert_eq!(get_with(&Anything, bad), 404, "{bad}");
        }
        for good in ["/", "/index.html", "/assets/index-DRkuJhwX.js", "/a_b.c-d"] {
            assert_eq!(get_with(&Anything, good), 200, "{good}");
        }
        assert_eq!(
            asset_path("/assets/maplibre-gl-worker-CMkqA50c.mjs").as_deref(),
            Some("assets/maplibre-gl-worker-CMkqA50c.mjs")
        );
        assert_eq!(asset_path("/").as_deref(), Some("index.html"));
        assert_eq!(asset_path("/%61.js").as_deref(), Some("a.js"));
    }

    #[test]
    fn unknown_page_paths_are_404_even_when_the_source_falls_back() {
        let listed = KnownAssets::new(FallsBack, ["index.html".into(), "assets/a.js".into()]);
        assert_eq!(get_with(&listed, "/"), 200);
        assert_eq!(get_with(&listed, "/assets/a.js"), 200);
        assert_eq!(get_with(&listed, "/nope.js"), 404);
        assert_eq!(get_with(&listed, "/region"), 404);
        // With no list (a development build), the start page served for
        // another path counts as missing.
        let unlisted = KnownAssets::new(FallsBack, Vec::new());
        assert_eq!(get_with(&unlisted, "/"), 200);
        assert_eq!(get_with(&unlisted, "/assets/a.js"), 200);
        assert_eq!(get_with(&unlisted, "/nope.js"), 404);
    }

    #[test]
    fn localhost_needs_both_loopback_addresses() {
        let local = "GET / HTTP/1.1\r\nHost: localhost:4321\r\n\r\n";
        let v6 = "GET / HTTP/1.1\r\nHost: [::1]:4321\r\n\r\n";
        let v4 = "GET / HTTP/1.1\r\nHost: 127.0.0.1:4321\r\n\r\n";
        let only_v4 = site(false);
        let r = handle(&req(local).unwrap(), &only_v4, &Files, &Echo);
        assert_eq!(r.status, 421);
        assert!(
            String::from_utf8_lossy(&r.body).contains("http://127.0.0.1:4321/"),
            "{r:?}"
        );
        assert_eq!(
            handle(&req(v6).unwrap(), &only_v4, &Files, &Echo).status,
            421
        );
        assert_eq!(
            handle(&req(v4).unwrap(), &only_v4, &Files, &Echo).status,
            200
        );
        let both = site(true);
        assert_eq!(
            handle(&req(local).unwrap(), &both, &Files, &Echo).status,
            200
        );
        assert_eq!(handle(&req(v6).unwrap(), &both, &Files, &Echo).status, 200);
        // An Origin of localhost is refused with the Host when ::1 is not held.
        let body = format!(
            "POST /api/app_info HTTP/1.1\r\nHost: 127.0.0.1:4321\r\nOrigin: http://localhost:4321\r\nContent-Type: application/json\r\nX-TM-Token: {KEY}\r\n\r\n"
        );
        assert_eq!(
            handle(&req(&body).unwrap(), &only_v4, &Files, &Echo).status,
            403
        );
        assert_eq!(
            handle(&req(&body).unwrap(), &both, &Files, &Echo).status,
            200
        );
    }

    // ------------------------------------------------ real sockets

    /// Starts a server on a free port; returns the port and the key.
    fn start(limits: Limits) -> (u16, String) {
        let listeners = bind(0).unwrap();
        let port = listeners.port();
        let token = new_token();
        let t = token.clone();
        std::thread::spawn(move || run(listeners, t, limits, Arc::new(Files), Arc::new(Echo)));
        (port, token)
    }

    fn connect(port: u16) -> TcpStream {
        let c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        c
    }

    /// Sends one request and returns the whole answer.
    fn send(port: u16, raw: &str) -> String {
        let mut c = connect(port);
        c.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        out
    }

    fn post(port: u16, token: &str, cmd: &str) -> String {
        send(
            port,
            &format!(
                "POST /api/{cmd} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-TM-Token: {token}\r\nContent-Length: 2\r\n\r\n{{}}"
            ),
        )
    }

    #[test]
    fn real_socket_round_trip() {
        let (port, token) = start(Limits::DEFAULT);
        let out = post(port, &token, "app_info");
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        assert!(out.contains("X-Content-Type-Options: nosniff"));
        assert!(out.ends_with(r#""cmd":"app_info"}"#), "{out}");
        let no_key = post(port, "", "app_info");
        assert!(no_key.starts_with("HTTP/1.1 401 "), "{no_key}");
        let wrong = post(port, &new_token(), "app_info");
        assert!(wrong.starts_with("HTTP/1.1 401 "), "{wrong}");
        let page = send(
            port,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    }

    #[test]
    fn idle_connections_do_not_delay_other_requests() {
        let (port, token) = start(Limits::DEFAULT);
        let idle: Vec<TcpStream> = (0..6).map(|_| connect(port)).collect();
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        let out = post(port, &token, "app_info");
        let took = t.elapsed();
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        assert!(took < Duration::from_millis(500), "took {took:?}");
        // The idle sockets are still open: nothing has been sent to them.
        for mut s in &idle {
            s.set_nonblocking(true).unwrap();
            let mut b = [0u8; 1];
            let r = s.read(&mut b);
            assert!(
                matches!(&r, Err(e) if e.kind() == io::ErrorKind::WouldBlock),
                "{r:?}"
            );
        }
        drop(idle);
    }

    #[test]
    fn a_dripped_request_is_cut_off_at_the_deadline() {
        let limits = Limits {
            read_deadline: Duration::from_millis(800),
            ..Limits::DEFAULT
        };
        let (port, token) = start(limits);
        let mut drip = connect(port);
        let mut drip_w = drip.try_clone().unwrap();
        let started = Instant::now();
        let dripper = std::thread::spawn(move || {
            let head = format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Slow: ");
            let mut sent = 0;
            // One byte every 100 ms, far longer than the deadline, stopping
            // when the server has closed the connection.
            for b in head.bytes().chain(std::iter::repeat(b'a')).take(60) {
                if drip_w.write_all(&[b]).is_err() {
                    break;
                }
                sent += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            sent
        });
        // Other requests are served meanwhile.
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        let out = post(port, &token, "app_info");
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        assert!(t.elapsed() < Duration::from_millis(500));
        let mut answer = String::new();
        let _ = drip.read_to_string(&mut answer);
        let cut = started.elapsed();
        assert!(answer.starts_with("HTTP/1.1 408 "), "{answer:?}");
        assert!(
            cut >= Duration::from_millis(700) && cut < Duration::from_millis(2500),
            "cut off after {cut:?}"
        );
        let _ = drip.shutdown(Shutdown::Both);
        dripper.join().unwrap();
    }

    #[test]
    fn connections_beyond_the_cap_get_503_and_the_server_recovers() {
        let limits = Limits {
            max_connections: 2,
            ..Limits::DEFAULT
        };
        let (port, token) = start(limits);
        let held: Vec<TcpStream> = (0..2).map(|_| connect(port)).collect();
        std::thread::sleep(Duration::from_millis(200));
        let mut extra = connect(port);
        extra
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut answer = String::new();
        let _ = extra.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 503 "), "{answer:?}");
        drop(held);
        // The held connections end; their places free up.
        let t = Instant::now();
        loop {
            let out = post(port, &token, "app_info");
            if out.starts_with("HTTP/1.1 200 OK\r\n") {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(3), "still refused: {out}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn a_panicking_command_answers_500_and_the_server_keeps_running() {
        let (port, token) = start(Limits::DEFAULT);
        let out = post(port, &token, "boom");
        assert!(out.starts_with("HTTP/1.1 500 "), "{out:?}");
        let body = out.split("\r\n\r\n").nth(1).unwrap();
        let v: Value = serde_json::from_str(body).unwrap();
        let msg = v["error"].as_str().unwrap();
        assert!(msg.contains("the test command panicked"), "{msg}");
        assert!(msg.contains("boom"), "{msg}");
        let next = post(port, &token, "app_info");
        assert!(next.starts_with("HTTP/1.1 200 OK\r\n"), "{next}");
    }

    #[test]
    fn localhost_is_refused_when_another_program_holds_the_ipv6_port() {
        // Another program takes [::1] first, then the server binds the same
        // port on 127.0.0.1.
        let squatter = TcpListener::bind(("::1", 0)).expect("this PC needs IPv6 loopback");
        let port = squatter.local_addr().unwrap().port();
        let listeners = bind(port).unwrap();
        assert!(listeners.v6.is_none());
        let token = new_token();
        std::thread::spawn(move || {
            run(
                listeners,
                token,
                Limits::DEFAULT,
                Arc::new(Files),
                Arc::new(Echo),
            )
        });
        let out = send(
            port,
            &format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        );
        assert!(out.starts_with("HTTP/1.1 421 "), "{out}");
        assert!(out.contains(&format!("http://127.0.0.1:{port}/")), "{out}");
        let out = send(
            port,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
        drop(squatter);
    }

    #[test]
    fn both_loopback_addresses_are_served_when_held() {
        let listeners = bind(0).unwrap();
        assert!(listeners.v6.is_some(), "this PC needs IPv6 loopback");
        let port = listeners.port();
        let token = new_token();
        std::thread::spawn(move || {
            run(
                listeners,
                token,
                Limits::DEFAULT,
                Arc::new(Files),
                Arc::new(Echo),
            )
        });
        let mut c = TcpStream::connect(("::1", port)).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(c, "GET / HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").unwrap();
        let mut out = String::new();
        let _ = c.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
    }
}

//! The HTTP transport: one blocking GET at a time. The [`Transport`] trait lets
//! the retry, resume, cancel, and HTML-detection logic in
//! [`crate::fetch::Fetcher`] be tested offline with a scripted server.

use std::io::Read;
use std::time::Duration;

/// User-Agent sent with every request: a generic client name and the crate
/// version, nothing about the user or the project.
pub const USER_AGENT: &str = concat!("public-data-fetcher/", env!("CARGO_PKG_VERSION"));

/// A GET request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// Full URL. For the Census Data API this is the only place the key
    /// appears, and only for the duration of the call.
    pub url: String,
    /// Optional byte range, `start..=end` (end open when `None`).
    pub range: Option<(u64, Option<u64>)>,
    /// Optional `If-Range` validator (an ETag or Last-Modified value).
    pub if_range: Option<String>,
}

impl HttpRequest {
    /// A plain GET.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            range: None,
            if_range: None,
        }
    }
}

/// A response with its body still unread.
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// URL after redirects (may contain the key; the fetcher redacts it).
    pub final_url: String,
    /// Header names in lowercase, in the order received.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Box<dyn Read + Send>,
}

impl HttpResponse {
    /// First header with this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Kinds of transport failure. All are retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportErrorKind {
    Timeout,
    Connect,
    Other,
}

/// A failure below HTTP: DNS, connect, TLS, timeout, broken connection.
#[derive(Clone, Debug)]
pub struct TransportError {
    pub kind: TransportErrorKind,
    /// Message from the client library. May contain the request URL; the
    /// fetcher scrubs it before it goes anywhere.
    pub message: String,
}

/// Something that can perform a GET.
pub trait Transport: Send + Sync {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// Timeouts and redirect policy for the real client.
#[derive(Clone, Debug)]
pub struct HttpConfig {
    pub user_agent: String,
    pub connect_timeout: Duration,
    /// Longest wait for the status line and headers.
    pub response_timeout: Duration,
    /// Longest silence between two reads of the body.
    pub read_timeout: Duration,
    pub max_redirects: u32,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            user_agent: USER_AGENT.to_string(),
            connect_timeout: Duration::from_secs(30),
            response_timeout: Duration::from_secs(120),
            read_timeout: Duration::from_secs(60),
            max_redirects: 5,
        }
    }
}

/// The real transport, built on `ureq` with rustls.
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    pub fn new(cfg: &HttpConfig) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(cfg.max_redirects)
            .user_agent(cfg.user_agent.as_str())
            // Ask for the bytes exactly as stored; .gz files must stay gzipped.
            .accept_encoding("identity")
            .timeout_connect(Some(cfg.connect_timeout))
            .timeout_recv_response(Some(cfg.response_timeout))
            .timeout_per_read(Some(cfg.read_timeout))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Transport for UreqTransport {
    fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        use ureq::ResponseExt;
        let mut r = self.agent.get(req.url.as_str());
        if let Some((start, end)) = req.range {
            let v = match end {
                Some(e) => format!("bytes={start}-{e}"),
                None => format!("bytes={start}-"),
            };
            r = r.header("Range", v.as_str());
        }
        if let Some(v) = &req.if_range {
            r = r.header("If-Range", v.as_str());
        }
        match r.call() {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let final_url = resp.get_uri().to_string();
                let headers = resp
                    .headers()
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str().to_ascii_lowercase(),
                            String::from_utf8_lossy(v.as_bytes()).into_owned(),
                        )
                    })
                    .collect();
                let body = resp.into_body().into_reader();
                Ok(HttpResponse {
                    status,
                    final_url,
                    headers,
                    body: Box::new(body),
                })
            }
            Err(e) => {
                let kind = match &e {
                    ureq::Error::Timeout(_) => TransportErrorKind::Timeout,
                    ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
                        TransportErrorKind::Connect
                    }
                    _ => TransportErrorKind::Other,
                };
                Err(TransportError {
                    kind,
                    message: e.to_string(),
                })
            }
        }
    }
}

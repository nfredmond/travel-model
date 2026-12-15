//! The Census Data API key and redaction.
//!
//! The key is held in [`ApiKey`], which has no `Display`, no `Serialize`, and
//! a `Debug` that prints only `ApiKey(redacted)`. The key leaves this type in
//! one place: the fetcher appends it to a request URL right before handing the
//! request to the transport. Every string that comes back from the transport
//! (error messages, final URLs after redirects) passes through [`Scrubber`],
//! and every URL that is displayed or stored passes through [`redact_url`].

use std::fmt;
use std::path::Path;

use crate::error::DataError;

/// Name of the environment variable (and `.env` entry) that holds the key.
pub const ENV_VAR: &str = "CENSUS_API_KEY";

/// The text that replaces a key in any URL or message.
pub const REDACTED: &str = "REDACTED";

/// A Census Data API key.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(redacted)")
    }
}

impl ApiKey {
    /// Wraps a key after checking that it is 8 to 128 ASCII letters and digits.
    /// The error never repeats the value.
    pub fn new(value: &str) -> Result<Self, DataError> {
        let v = value.trim();
        if v.len() < 8 || v.len() > 128 || !v.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(DataError::InvalidApiKey(
                "a Census API key is 8 to 128 letters and digits; the value given is not"
                    .to_string(),
            ));
        }
        Ok(Self(v.to_string()))
    }

    /// Reads the key from the `CENSUS_API_KEY` environment variable. Returns
    /// `Ok(None)` when the variable is unset or empty.
    pub fn from_env() -> Result<Option<Self>, DataError> {
        match std::env::var(ENV_VAR) {
            Ok(v) if !v.trim().is_empty() => Self::new(&v).map(Some).map_err(|_| {
                DataError::InvalidApiKey(format!(
                    "the {ENV_VAR} environment variable is set but is not a valid key \
                     (expected letters and digits only)"
                ))
            }),
            _ => Ok(None),
        }
    }

    /// Reads the key from the environment, then, if it is not there, from a
    /// `.env` file (for development). A missing `.env` file is not an error.
    pub fn from_env_or_dotenv(dotenv: &Path) -> Result<Option<Self>, DataError> {
        if let Some(k) = Self::from_env()? {
            return Ok(Some(k));
        }
        let text = match std::fs::read_to_string(dotenv) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        match dotenv_value(&text, ENV_VAR) {
            Some(v) if !v.is_empty() => Self::new(&v).map(Some).map_err(|_| {
                DataError::InvalidApiKey(format!(
                    "{ENV_VAR} in {} is not a valid key (expected letters and digits only)",
                    dotenv.display()
                ))
            }),
            _ => Ok(None),
        }
    }

    /// The raw key, for building the request URL and for scrubbing. Crate-only.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

/// Finds `NAME=value` in `.env` text. Accepts `export NAME=value`, single or
/// double quotes, and `#` comments on their own lines.
fn dotenv_value(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() != name {
            continue;
        }
        let v = v.trim();
        let v = if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
            || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
        {
            &v[1..v.len() - 1]
        } else {
            // Strip a trailing comment on an unquoted value.
            v.split(" #").next().unwrap_or(v).trim()
        };
        return Some(v.to_string());
    }
    None
}

/// Replaces the value of every `key=` query parameter with `REDACTED`.
/// The parameter name match is case-insensitive.
pub fn redact_url(url: &str) -> String {
    let Some(qpos) = url.find('?') else {
        return url.to_string();
    };
    let (base, query) = url.split_at(qpos + 1);
    let (query, fragment) = match query.find('#') {
        Some(h) => query.split_at(h),
        None => (query, ""),
    };
    let parts: Vec<String> = query
        .split('&')
        .map(|p| match p.split_once('=') {
            Some((k, _)) if k.eq_ignore_ascii_case("key") => format!("{k}={REDACTED}"),
            _ => p.to_string(),
        })
        .collect();
    format!("{base}{}{fragment}", parts.join("&"))
}

/// Removes known secret values, and any `key=` URL parameter, from text.
#[derive(Clone, Default)]
pub(crate) struct Scrubber {
    secrets: Vec<String>,
}

impl fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Scrubber({} secrets)", self.secrets.len())
    }
}

impl Scrubber {
    pub(crate) fn add(&mut self, key: &ApiKey) {
        if !self.secrets.iter().any(|s| s == key.expose()) {
            self.secrets.push(key.expose().to_string());
        }
    }

    pub(crate) fn scrub(&self, text: &str) -> String {
        let mut out = text.to_string();
        for s in &self.secrets {
            if !s.is_empty() {
                out = out.replace(s.as_str(), REDACTED);
            }
        }
        scrub_key_params(&out)
    }
}

/// Redacts `key=<value>` wherever it appears in free text, such as an error
/// message that embeds a URL.
fn scrub_key_params(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let is_param_start = i == 0 || matches!(bytes[i - 1], b'?' | b'&' | b' ' | b'"' | b'\'');
        if is_param_start && lower[i..].starts_with("key=") {
            out.push_str(&text[i..i + 4]);
            out.push_str(REDACTED);
            i += 4;
            while i < text.len() && !matches!(bytes[i], b'&' | b' ' | b'"' | b'\'' | b'#' | b'\n') {
                i += 1;
            }
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn debug_hides_value() {
        let k = ApiKey::new(FAKE).unwrap();
        let s = format!("{k:?}");
        assert!(!s.contains(FAKE));
        assert_eq!(s, "ApiKey(redacted)");
    }

    #[test]
    fn invalid_key_error_does_not_echo_value() {
        let bad = "abc&def=ghijklmnop";
        let e = ApiKey::new(bad).unwrap_err().to_string();
        assert!(!e.contains(bad));
        assert!(ApiKey::new("short").is_err());
    }

    #[test]
    fn url_redaction() {
        let u =
            format!("https://api.census.gov/data/2024/acs/acs5?get=NAME&for=state:50&key={FAKE}");
        let r = redact_url(&u);
        assert!(!r.contains(FAKE));
        assert!(r.ends_with("&key=REDACTED"));
        assert!(r.contains("get=NAME&for=state:50"));
        let u2 = format!("https://x.test/p?KEY={FAKE}&a=1#frag");
        assert_eq!(redact_url(&u2), "https://x.test/p?KEY=REDACTED&a=1#frag");
        assert_eq!(redact_url("https://x.test/p"), "https://x.test/p");
        // A parameter that merely ends in "key" is left alone.
        assert_eq!(
            redact_url("https://x.test/?monkey=1"),
            "https://x.test/?monkey=1"
        );
    }

    #[test]
    fn scrubber_removes_literal_and_params() {
        let mut s = Scrubber::default();
        s.add(&ApiKey::new(FAKE).unwrap());
        let msg = format!("bad uri https://h/x?for=a&key={FAKE} and raw {FAKE} end");
        let out = s.scrub(&msg);
        assert!(!out.contains(FAKE), "{out}");
        // A different key in a URL is caught by the parameter rule alone.
        let out2 = Scrubber::default().scrub("GET https://h/x?key=zzzzzzzzzz&a=1 failed");
        assert_eq!(out2, "GET https://h/x?key=REDACTED&a=1 failed");
    }

    #[test]
    fn dotenv_parsing() {
        let text = format!("# comment\nOTHER=1\nexport CENSUS_API_KEY=\"{FAKE}\"\n");
        assert_eq!(dotenv_value(&text, ENV_VAR).as_deref(), Some(FAKE));
        assert_eq!(
            dotenv_value("CENSUS_API_KEY=abc123 # note", ENV_VAR).as_deref(),
            Some("abc123")
        );
        assert_eq!(
            dotenv_value("CENSUS_API_KEY=", ENV_VAR).as_deref(),
            Some("")
        );
        assert_eq!(dotenv_value("X=1", ENV_VAR), None);
    }

    #[test]
    fn dotenv_file_error_names_file_not_value() {
        let dir = std::env::temp_dir().join(format!("tm-data-dotenv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(".env");
        std::fs::write(&p, "CENSUS_API_KEY=not-a-valid-key!\n").unwrap();
        // Only meaningful when the variable is not set in this process.
        if std::env::var(ENV_VAR)
            .map(|v| v.trim().is_empty())
            .unwrap_or(true)
        {
            let e = ApiKey::from_env_or_dotenv(&p).unwrap_err().to_string();
            assert!(!e.contains("not-a-valid-key!"), "{e}");
            assert!(e.contains(".env"));
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

//! Dedicated credentials and destination. Never consult the host's OTLP environment.
mod auth;
pub(crate) mod settings;
use crate::env_access;
use reqwest::{
    Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::de::{Deserializer, Error as _, MapAccess, Visitor};
use std::{fmt, io::Read, path::Path};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 32;

/// An explicit snapshot for embedders, or instructions to resolve the host's
/// user settings once Cordis services are available. Never log either form.
#[derive(Clone)]
pub struct Config {
    pub(crate) source: Source,
    pub(crate) directory: Option<std::path::PathBuf>,
    pub(crate) business_logs: bool,
}

#[derive(Clone)]
pub(crate) enum Source {
    Hosted,
    Explicit(Box<Target>),
}

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) traces: Option<Url>,
    pub(crate) metrics: Option<Url>,
    pub(crate) logs: Option<Url>,
    pub(crate) headers: HeaderMap,
    pub(crate) roots: Vec<reqwest::Certificate>,
    pub(crate) identity: Option<reqwest::Identity>,
    pub(crate) certificate_id: Option<[u8; 32]>,
}

/// Invalid or incomplete opt-in configuration. No secret or destination in diagnostics.
#[derive(Debug)]
pub struct ConfigError;

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid OTel telemetry configuration")
    }
}
impl std::error::Error for ConfigError {}

impl Config {
    /// Resolve registered settings once the host environment service is ready.
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        Self::try_from_lookup(|key| {
            env_access::ENVIRONMENT
                .read(key)
                .map_err(|_| ConfigError)?
                .map(|value| value.into_string().map_err(|_| ConfigError))
                .transpose()
        })
        .map(|config| {
            config.map(|mut config| {
                config.directory = user_storage();
                config
            })
        })
    }

    /// Opt an embedded, single-host process into independent business diagnostics.
    /// The caller must own the process, including all producers of these events.
    /// A missing Logs destination always disables the receiver.
    pub fn with_business_logs(mut self) -> Self {
        self.business_logs = true;
        self
    }

    /// Set a private, absolute storage directory for a standalone embedder.
    /// Custom lookups do not implicitly write to the account's home directory.
    pub fn with_storage_dir(mut self, directory: std::path::PathBuf) -> Result<Self, ConfigError> {
        if !directory.is_absolute() {
            return Err(ConfigError);
        }
        self.directory = Some(directory);
        Ok(self)
    }

    pub(crate) fn storage_dir(&self) -> Option<std::path::PathBuf> {
        if matches!(self.source, Source::Hosted) {
            return user_storage();
        }
        self.directory.clone()
    }

    /// Read a snapshot without mutating the process environment.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ConfigError> {
        Self::try_from_lookup(|key| Ok(get(key)))
    }

    // A failed read of a credential or CA must never look like an unset option.
    fn try_from_lookup(
        get: impl Fn(&str) -> Result<Option<String>, ConfigError>,
    ) -> Result<Option<Self>, ConfigError> {
        let flag = |key: &str| match get(key)?.as_deref() {
            Some("true" | "1") => Ok(true),
            None | Some("false" | "0") => Ok(false),
            _ => Err(ConfigError),
        };
        if !flag(env_access::ENABLED)? {
            return Ok(None);
        }
        let allow_http = flag(env_access::ALLOW_HTTP)?;
        let endpoint = parse_endpoint(&get(env_access::ENDPOINT)?.ok_or(ConfigError)?, allow_http)?;
        // All three requests reuse the same credentials. Never forward them to another origin.
        let extra = |key| -> Result<Option<Url>, ConfigError> {
            get(key)?
                .map(|raw| {
                    let url = parse_endpoint(&raw, allow_http)?;
                    if url.origin() != endpoint.origin() || url == endpoint {
                        return Err(ConfigError);
                    }
                    Ok(url)
                })
                .transpose()
        };
        let metrics = extra(env_access::METRICS)?;
        let logs = extra(env_access::LOGS)?;
        if logs.is_some() && logs == metrics {
            return Err(ConfigError);
        }
        let roots = roots(get(env_access::CA_FILE)?.as_deref(), &endpoint)?;
        let headers = match (get(env_access::HEADERS)?, get(env_access::HEADERS_FILE)?) {
            (None, None) => HeaderMap::new(),
            (Some(value), None) => parse_headers(value.as_bytes())?,
            (None, Some(path)) => parse_headers(&read_local(&path, MAX_HEADER_BYTES)?)?,
            (Some(_), Some(_)) => return Err(ConfigError),
        };
        Ok(Some(Self {
            source: Source::Explicit(Box::new(Target {
                traces: Some(endpoint),
                metrics,
                logs,
                headers,
                roots,
                identity: None,
                certificate_id: None,
            })),
            directory: None,
            business_logs: false,
        }))
    }
}

// Resolve only the user root, never the current workspace or a project setting.
fn user_storage() -> Option<std::path::PathBuf> {
    let root = match env_access::ENVIRONMENT.read(env_access::CONFIG_DIR).ok()? {
        Some(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
        _ => std::env::home_dir()?.join(".cac"),
    };
    root.is_absolute().then(|| root.join("otel-telemetry"))
}

fn roots(path: Option<&str>, endpoint: &Url) -> Result<Vec<reqwest::Certificate>, ConfigError> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    if endpoint.scheme() != "https" {
        return Err(ConfigError);
    }
    let pem = read_local(path, 1024 * 1024)?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| ConfigError)?;
    if roots.is_empty() {
        return Err(ConfigError);
    }
    Ok(roots)
}

fn parse_endpoint(raw: &str, allow_http: bool) -> Result<Url, ConfigError> {
    // URL parsing alone normalizes empty userinfo, stray slashes and control characters.
    let (authority, _) = raw
        .split_once(':')
        .and_then(|(_, rest)| rest.strip_prefix("//"))
        .and_then(|rest| rest.split_once('/'))
        .ok_or(ConfigError)?;
    let endpoint = Url::parse(raw).map_err(|_| ConfigError)?;
    let local = endpoint.host_str().is_some_and(|host| {
        matches!(host, "localhost" | "[::1]")
            || host
                .parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if authority.is_empty()
        || authority.contains('@')
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || !endpoint.has_host()
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
        || endpoint.path().trim_matches('/').is_empty()
        || !(endpoint.scheme() == "https" || endpoint.scheme() == "http" && (local || allow_http))
    {
        return Err(ConfigError);
    }
    Ok(endpoint)
}

fn parse_headers(bytes: &[u8]) -> Result<HeaderMap, ConfigError> {
    if bytes.len() > MAX_HEADER_BYTES {
        return Err(ConfigError);
    }
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let headers = parser
        .deserialize_map(RequestHeaders)
        .map_err(|_| ConfigError)?;
    parser.end().map_err(|_| ConfigError)?;
    Ok(headers)
}

// Inspect entries before JSON object construction can discard duplicate keys.
struct RequestHeaders;

impl<'de> Visitor<'de> for RequestHeaders {
    type Value = HeaderMap;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object of HTTP header names and string values")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<HeaderMap, M::Error> {
        let mut headers = HeaderMap::new();
        let invalid = || M::Error::custom(ConfigError);
        while let Some((key, value)) = map.next_entry::<String, String>()? {
            let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| invalid())?;
            if headers.len() >= MAX_HEADERS
                || headers.contains_key(&name)
                || transport_header(&name)
            {
                return Err(invalid());
            }
            let mut value = HeaderValue::from_str(&value).map_err(|_| invalid())?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        Ok(headers)
    }
}

// The HTTP client owns routing, connection management, framing and payload encoding.
fn transport_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "http2-settings"
            | "expect"
            | "content-length"
            | "content-type"
            | "content-encoding"
            | "accept-encoding"
    )
}

// Only operator-selected, bounded regular files. Never resolve secrets relative to the repo.
fn read_local(path: &str, limit: usize) -> Result<Vec<u8>, ConfigError> {
    if !Path::new(path).is_absolute()
        || path.starts_with(r"\\")
        || path.starts_with("//")
        || !Path::new(path).is_file()
    {
        return Err(ConfigError);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| ConfigError)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ConfigError)?;
    if bytes.len() > limit {
        return Err(ConfigError);
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "../tests/unit/config.rs"]
mod tests;

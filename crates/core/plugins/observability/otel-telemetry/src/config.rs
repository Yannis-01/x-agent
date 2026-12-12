//! Dedicated credentials and destination. Never consult the host's OTLP environment.
use reqwest::{
    Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::de::{Deserializer, Error as _, MapAccess, Visitor};
use std::{env, fmt, io::Read, path::Path};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_HEADERS: usize = 32;

/// Validated, plugin-private destination. Deliberately has no Debug or serialization.
#[derive(Clone)]
pub struct Config {
    pub(crate) endpoint: Url,
    pub(crate) headers: HeaderMap,
    pub(crate) roots: Vec<reqwest::Certificate>,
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
    /// Disabled unless explicitly enabled by the operator.
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        Self::from_lookup(|key| env::var_os(key).map(|v| v.into_string().unwrap_or_default()))
    }

    /// Read a snapshot without mutating the process environment.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Option<Self>, ConfigError> {
        let flag = |key| match get(key).as_deref() {
            Some("true" | "1") => Ok(true),
            None | Some("false" | "0") => Ok(false),
            _ => Err(ConfigError),
        };
        if !flag("CODEAGENT_OTEL_ENABLED")? {
            return Ok(None);
        }
        let endpoint = traces_endpoint(
            &get("CODEAGENT_OTEL_TRACES_ENDPOINT").ok_or(ConfigError)?,
            flag("CODEAGENT_OTEL_ALLOW_INSECURE_HTTP")?,
        )?;
        let roots = match get("CODEAGENT_OTEL_CA_FILE") {
            Some(path) if endpoint.scheme() == "https" => {
                let pem = read_local(&path, 1024 * 1024)?;
                let roots = reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| ConfigError)?;
                if roots.is_empty() {
                    return Err(ConfigError);
                }
                roots
            }
            Some(_) => return Err(ConfigError),
            None => Vec::new(),
        };
        let headers = match (
            get("CODEAGENT_OTEL_HEADERS"),
            get("CODEAGENT_OTEL_HEADERS_FILE"),
        ) {
            (None, None) => HeaderMap::new(),
            (Some(value), None) => parse_headers(value.as_bytes())?,
            (None, Some(path)) => parse_headers(&read_local(&path, MAX_HEADER_BYTES)?)?,
            (Some(_), Some(_)) => return Err(ConfigError),
        };
        Ok(Some(Self {
            endpoint,
            headers,
            roots,
        }))
    }
}

fn traces_endpoint(raw: &str, allow_http: bool) -> Result<Url, ConfigError> {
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

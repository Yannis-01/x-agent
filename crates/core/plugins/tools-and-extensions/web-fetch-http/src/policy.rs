//! URL validation, content-type classification and charset handling: the pure,
//! network-free half of the fetch provider.

use web_contracts::{WebError, WebErrorCode};

/// Maximum accepted request URL length.
pub const WEB_FETCH_MAX_URL_LENGTH: usize = 2048;

/// The body kinds this provider decodes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FetchableKind {
    Html,
    Text,
}

/// Parse a request URL and enforce scheme and credential restrictions before
/// any destination is resolved.
pub fn parse_fetch_url(input: &str) -> Result<url::Url, WebError> {
    let url = url::Url::parse(input).map_err(|error| {
        WebError::new(WebErrorCode::InvalidUrl, format!("invalid URL: {error}"))
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(WebError::new(
            WebErrorCode::InvalidUrl,
            format!(
                "unsupported URL scheme \"{}\" (only http and https are allowed)",
                url.scheme()
            ),
        ));
    }
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return Err(WebError::new(
            WebErrorCode::BlockedUrl,
            "credentials in URLs are not allowed",
        ));
    }
    Ok(url)
}

/// Validate a request URL against the complete pre-network policy.
pub fn validate_fetch_url(input: &str) -> Result<url::Url, WebError> {
    if input.chars().count() > WEB_FETCH_MAX_URL_LENGTH {
        return Err(WebError::new(
            WebErrorCode::InvalidUrl,
            format!("URL exceeds the maximum length of {WEB_FETCH_MAX_URL_LENGTH}"),
        ));
    }
    parse_fetch_url(input)
}

/// Two URLs are same-origin when scheme, host and port match.
pub fn is_same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Classify a `Content-Type` into a decodable kind, or `None` when the type is
/// not decodable (for example a binary format).
pub fn classify_content_type(content_type: Option<&str>) -> Option<FetchableKind> {
    let mime = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime == "text/html" || mime == "application/xhtml+xml" {
        return Some(FetchableKind::Html);
    }
    if mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/xml"
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
    {
        return Some(FetchableKind::Text);
    }
    None
}

/// Extract the lower-cased `charset` parameter, if declared.
pub fn parse_charset(content_type: Option<&str>) -> Option<String> {
    content_type?
        .split(';')
        .skip(1)
        .map(str::trim)
        .find(|parameter| {
            parameter
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("charset="))
        })
        .map(|parameter| parameter[8..].trim().trim_matches('"').to_ascii_lowercase())
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

//! Bounded HTTP(S) retrieval for the web access seam: validates URLs, follows
//! only same-origin redirects, enforces time and size limits, and decodes text.

use crate::policy::{
    FetchableKind, classify_content_type, is_same_origin, parse_charset, validate_fetch_url,
};
use futures_util::StreamExt;
use std::time::Duration;
use url::Url;
use web_contracts::{
    WebError, WebErrorCode, WebFetchBody, WebFetchProvider, WebFetchRequest, WebFetchResult,
};

/// Resolved provider limits. Product defaults are supplied by the assembling host.
#[derive(Clone, Copy, Debug)]
pub struct HttpFetchLimits {
    /// Maximum response body size in bytes; a longer stream is cut, not rejected.
    pub max_response_bytes: usize,
    /// Maximum decoded body length in characters.
    pub max_body_chars: usize,
    /// Default fetch timeout.
    pub timeout: Duration,
    /// Maximum number of same-origin redirect hops.
    pub max_redirects: usize,
    /// `User-Agent` header sent on every request.
    pub user_agent: &'static str,
}

/// Stable id this provider registers under.
pub const LOCAL_FETCH_PROVIDER_ID: &str = "http";

/// The anonymous HTTP(S) fetch provider. Requests carry no browser cookies or
/// ambient credentials.
pub struct HttpFetchProvider {
    limits: HttpFetchLimits,
    client: reqwest::Client,
}

impl HttpFetchProvider {
    pub fn new(limits: HttpFetchLimits) -> Result<Self, WebError> {
        if limits.max_response_bytes == 0 || limits.max_body_chars == 0 {
            return Err(WebError::new(
                WebErrorCode::Provider,
                "fetch limits must be positive",
            ));
        }
        let client = reqwest::Client::builder()
            .timeout(limits.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(limits.user_agent)
            .build()
            .map_err(|error| {
                WebError::new(
                    WebErrorCode::Provider,
                    format!("HTTP client initialization failed: {error}"),
                )
            })?;
        Ok(Self { limits, client })
    }

    pub fn limits(&self) -> HttpFetchLimits {
        self.limits
    }
}

impl WebFetchProvider for HttpFetchProvider {
    fn id(&self) -> &str {
        LOCAL_FETCH_PROVIDER_ID
    }

    fn available(&self) -> bool {
        true
    }

    fn fetch(&self, request: WebFetchRequest) -> web_contracts::WebFetchFuture<'_> {
        Box::pin(async move { self.follow_and_read(&request.url).await })
    }
}

impl HttpFetchProvider {
    /// Follow same-origin redirects up to the hop cap, then read the final response.
    async fn follow_and_read(&self, initial_url: &str) -> Result<WebFetchResult, WebError> {
        let mut current = validate_fetch_url(initial_url)?;
        let mut redirects_followed = 0;

        loop {
            let response = self
                .client
                .get(current.as_str())
                .send()
                .await
                .map_err(|error| self.translate(error))?;

            if is_redirect_status(response.status().as_u16()) {
                if redirects_followed >= self.limits.max_redirects {
                    return Err(WebError::new(
                        WebErrorCode::Redirect,
                        format!(
                            "exceeded the maximum of {} redirects",
                            self.limits.max_redirects
                        ),
                    ));
                }
                let Some(location) = response.headers().get(reqwest::header::LOCATION).cloned()
                else {
                    return Err(WebError::new(
                        WebErrorCode::Provider,
                        "redirect response without a Location header",
                    ));
                };
                let location = location.to_str().map_err(|_| {
                    WebError::new(
                        WebErrorCode::Provider,
                        "redirect Location is not valid UTF-8",
                    )
                })?;
                let target = current.join(location).map_err(|error| {
                    WebError::new(
                        WebErrorCode::Provider,
                        format!("invalid redirect Location \"{location}\": {error}"),
                    )
                })?;
                if !is_same_origin(&current, &target) {
                    // Each new origin requires a fresh, independently approved call.
                    return Ok(WebFetchResult {
                        url: current.to_string(),
                        status_code: response.status().as_u16(),
                        body: WebFetchBody::Text {
                            content: format!(
                                "Redirect to {target} crosses to another origin. Fetch {target} directly to continue."
                            ),
                        },
                        truncated: false,
                    });
                }
                redirects_followed += 1;
                current = target;
                continue;
            }

            return self.read_response(current, response).await;
        }
    }

    async fn read_response(
        &self,
        final_url: Url,
        response: reqwest::Response,
    ) -> Result<WebFetchResult, WebError> {
        let status_code = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let Some(kind) = classify_content_type(content_type.as_deref()) else {
            return Err(WebError::new(
                WebErrorCode::UnsupportedContentType,
                "the response content type is not decodable text",
            ));
        };

        if let Some(length) = response.content_length() {
            if length > self.limits.max_response_bytes as u64 {
                return Err(WebError::new(
                    WebErrorCode::TooLarge,
                    format!(
                        "response exceeds the maximum of {} bytes",
                        self.limits.max_response_bytes
                    ),
                ));
            }
        }

        let mut remaining = self.limits.max_response_bytes;
        let mut bytes = Vec::new();
        let mut truncated = false;
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| self.translate(error))?;
            if chunk.len() > remaining {
                bytes.extend_from_slice(&chunk[..remaining]);
                truncated = true;
                break;
            }
            bytes.extend_from_slice(&chunk);
            remaining -= chunk.len();
        }

        let decoded = decode_body(&bytes, content_type.as_deref())?;
        let truncated = truncated || decoded.chars().count() > self.limits.max_body_chars;
        let content = take_chars(&decoded, self.limits.max_body_chars);
        let body = match kind {
            FetchableKind::Html => WebFetchBody::Html { content },
            FetchableKind::Text => WebFetchBody::Text { content },
        };
        Ok(WebFetchResult {
            url: final_url.to_string(),
            status_code,
            body,
            truncated,
        })
    }

    fn translate(&self, error: reqwest::Error) -> WebError {
        if error.is_timeout() {
            WebError::new(WebErrorCode::Provider, "web fetch timed out")
        } else if error.is_connect() {
            WebError::new(
                WebErrorCode::Provider,
                format!("web fetch connection failed: {}", error.without_url()),
            )
        } else {
            WebError::new(
                WebErrorCode::Provider,
                format!("web fetch failed: {}", error.without_url()),
            )
        }
    }
}

fn decode_body(bytes: &[u8], content_type: Option<&str>) -> Result<String, WebError> {
    match parse_charset(content_type).as_deref() {
        None | Some("utf-8" | "utf8") => Ok(String::from_utf8_lossy(bytes).into_owned()),
        // Only UTF-8 is decoded; other declared charsets are refused rather than misread.
        Some(other) => Err(WebError::new(
            WebErrorCode::UnsupportedContentType,
            format!("unsupported charset \"{other}\""),
        )),
    }
}

fn take_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    value.chars().take(max).collect()
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

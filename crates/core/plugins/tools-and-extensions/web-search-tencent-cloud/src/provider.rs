//! Yuanbao `SearchPro` over the generic search seam. Signing and the reply
//! envelope are the only service-specific knowledge here.

use crate::signing;
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use web_contracts::{
    WebError, WebErrorCode, WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource,
};

/// Stable id this provider registers under.
pub const TENCENT_CLOUD_SEARCH_PROVIDER_ID: &str = "tencent_cloud";

/// Largest reply the provider reads, in bytes.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Largest excerpt handed to the model, in characters.
const MAX_EXCERPT_CHARS: usize = 2_000;
/// Largest error excerpt kept from a failed reply.
const MAX_ERROR_CHARS: usize = 300;

/// The result counts `SearchPro` accepts. A request for fewer results is
/// rounded up, never down; the runtime then cuts the reply to `max_results`.
const ALLOWED_COUNTS: [usize; 5] = [10, 20, 30, 40, 50];

/// Credentials and request policy of one provider instance.
#[derive(Clone)]
pub struct ProviderConfig {
    pub secret_id: String,
    pub secret_key: String,
    pub timeout: Duration,
}

/// The Yuanbao search backend registered into [`WebRuntime`](web_contracts::WebRuntime).
pub struct TencentCloudSearchProvider {
    config: ProviderConfig,
    client: reqwest::Client,
}

impl TencentCloudSearchProvider {
    pub fn new(config: ProviderConfig) -> Result<Self, WebError> {
        if config.secret_id.trim().is_empty() || config.secret_key.trim().is_empty() {
            return Err(WebError::new(
                WebErrorCode::Provider,
                "Tencent Cloud credentials are required",
            ));
        }
        let client = reqwest::Client::builder()
            .timeout(config.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                WebError::new(
                    WebErrorCode::Provider,
                    format!("HTTP client initialization failed: {}", error.without_url()),
                )
            })?;
        Ok(Self { config, client })
    }

    /// Perform one signed request and map the reply onto the seam.
    async fn run(&self, request: &WebSearchRequest) -> Result<WebSearchResult, WebError> {
        let count = allowed_count(request.max_results);
        let body = request_body(&request.query, count);
        let signed = signing::sign_request(
            &self.config.secret_id,
            &self.config.secret_key,
            &body,
            now(),
        );
        let mut builder = self.client.post(&signed.url);
        for (name, value) in &signed.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let response = builder
            .body(signed.body)
            .send()
            .await
            .map_err(|error| self.translate(error))?;
        let status = response.status().as_u16();
        let bytes = read_bounded(response).await?;
        if !(200..300).contains(&status) {
            return Err(WebError::new(
                WebErrorCode::Provider,
                format!(
                    "the search endpoint returned HTTP {status}: {}",
                    compact(&String::from_utf8_lossy(&bytes), MAX_ERROR_CHARS)
                ),
            ));
        }
        let reply: Value = serde_json::from_slice(&bytes).map_err(|_| {
            WebError::new(
                WebErrorCode::Provider,
                "the search endpoint returned a body that is not valid JSON",
            )
        })?;
        Ok(WebSearchResult {
            content: None,
            sources: parse_reply(&reply)?,
            truncated: false,
        })
    }

    fn translate(&self, error: reqwest::Error) -> WebError {
        if error.is_timeout() {
            WebError::new(WebErrorCode::Provider, "web search timed out")
        } else if error.is_connect() {
            WebError::new(
                WebErrorCode::Provider,
                format!("web search connection failed: {}", error.without_url()),
            )
        } else {
            WebError::new(
                WebErrorCode::Provider,
                format!("web search failed: {}", error.without_url()),
            )
        }
    }
}

impl WebSearchProvider for TencentCloudSearchProvider {
    fn id(&self) -> &str {
        TENCENT_CLOUD_SEARCH_PROVIDER_ID
    }

    fn available(&self) -> bool {
        // Both secrets are required to sign a request. This stays a cheap
        // local check; enablement that needs a remote answer belongs to a
        // provider that owns that answer and reports it through `refresh`.
        !self.config.secret_id.trim().is_empty() && !self.config.secret_key.trim().is_empty()
    }

    fn search(&self, request: WebSearchRequest) -> web_contracts::WebSearchFuture<'_> {
        Box::pin(async move { self.run(&request).await })
    }
}

/// The `SearchPro` request body.
pub(crate) fn request_body(query: &str, count: usize) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "Query": query.trim(), "Cnt": count }))
        .expect("a two-field object serializes")
}

/// The smallest accepted count that is not below the requested limit.
pub(crate) fn allowed_count(max_results: Option<usize>) -> usize {
    let wanted = max_results.unwrap_or(ALLOWED_COUNTS[0]).max(1);
    ALLOWED_COUNTS
        .iter()
        .copied()
        .find(|count| *count >= wanted)
        .unwrap_or(ALLOWED_COUNTS[ALLOWED_COUNTS.len() - 1])
}

/// Map the Yuanbao envelope onto portable sources. `Pages` is an array of
/// JSON strings, so each element is decoded before its fields are read.
fn parse_reply(reply: &Value) -> Result<Vec<WebSearchSource>, WebError> {
    let pages = parse_pages(reply)?;
    Ok(pages_to_sources(pages))
}

/// Decode every element of the `Response.Pages` string array.
pub(crate) fn parse_pages(reply: &Value) -> Result<Vec<Value>, WebError> {
    let response = reply
        .get("Response")
        .ok_or_else(|| service_error("the search endpoint returned no Response object"))?;
    if let Some(error) = response.get("Error").filter(|value| value.is_object()) {
        let code = error
            .get("Code")
            .and_then(Value::as_str)
            .unwrap_or("UnknownError");
        let message = error
            .get("Message")
            .and_then(Value::as_str)
            .unwrap_or("the search service rejected the request");
        return Err(service_error(&format!(
            "the search service returned an error: {code}: {}",
            compact(message, MAX_ERROR_CHARS)
        )));
    }
    let pages = response
        .get("Pages")
        .ok_or_else(|| service_error("the search endpoint returned no Pages array"))?;
    let pages = pages
        .as_array()
        .ok_or_else(|| service_error("the search endpoint returned no Pages array"))?;
    Ok(pages
        .iter()
        .filter_map(|page| page.as_str())
        .filter_map(|page| serde_json::from_str::<Value>(page).ok())
        .collect())
}

pub(crate) fn pages_to_sources(hits: Vec<Value>) -> Vec<WebSearchSource> {
    hits.iter()
        .filter_map(|page| {
            let url = text(page, &["url"])?;
            if !is_http_url(&url) {
                return None;
            }
            Some(WebSearchSource {
                url,
                title: text(page, &["title"]),
                snippet: text(page, &["passage"]).map(|value| compact(&value, MAX_EXCERPT_CHARS)),
                summary: text(page, &["content"]).map(|value| compact(&value, MAX_EXCERPT_CHARS)),
                published_at: text(page, &["date"]),
            })
        })
        .collect()
}

/// The first non-blank string among `names`, trimmed.
fn text(page: &Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        page.get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

/// Whether `value` is an absolute http(s) URL.
fn is_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .ok()
        .is_some_and(|url| matches!(url.scheme(), "http" | "https"))
}

fn service_error(message: &str) -> WebError {
    WebError::new(WebErrorCode::Provider, message.to_owned())
}

/// The current Unix time. A clock before the epoch signs with timestamp 0,
/// which the service rejects; that is better than panicking on the clock.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

async fn read_bounded(response: reqwest::Response) -> Result<Vec<u8>, WebError> {
    let too_large = || {
        WebError::new(
            WebErrorCode::TooLarge,
            format!("the search reply exceeds the maximum of {MAX_RESPONSE_BYTES} bytes"),
        )
    };
    let mut response = response;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        WebError::new(
            WebErrorCode::Provider,
            format!("failed to read the search reply: {}", error.without_url()),
        )
    })? {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Shorten `text` for an error message or a long excerpt, and drop control
/// characters that would break a single-line message.
fn compact(text: &str, max: usize) -> String {
    let flattened: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if flattened.chars().count() <= max {
        return flattened;
    }
    let mut shortened = flattened.chars().take(max).collect::<String>();
    shortened.push_str("...");
    shortened
}

#[cfg(test)]
#[path = "../tests/unit/provider.rs"]
mod tests;

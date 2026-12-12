//! Configurable HTTP search backend. It renders the host-supplied request
//! template, sends it with the configured headers and maps the reply onto the
//! seam's portable source shape.

use crate::parse::{ResponseShape, extract_hits, extract_summary, is_http_url};
use serde_json::{Map, Value};
use std::time::Duration;
use web_contracts::{
    WebError, WebErrorCode, WebSearchProvider, WebSearchRequest, WebSearchResult, WebSearchSource,
};

/// Stable id this provider registers under.
pub const LOCAL_SEARCH_PROVIDER_ID: &str = "http";

/// Largest reply the provider reads, in bytes.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Largest excerpt handed to the model, in characters.
const MAX_EXCERPT_CHARS: usize = 2_000;
/// Largest error excerpt kept from a non-success reply.
const MAX_ERROR_CHARS: usize = 300;

/// Request and reply mapping, supplied by the assembling host.
#[derive(Clone, Debug)]
pub struct HttpSearchConfig {
    /// Absolute http(s) endpoint that answers searches.
    pub url: String,
    /// Headers sent on every request, typically authentication.
    pub headers: Vec<(String, String)>,
    /// JSON body template holding the `{{query}}` and `{{limit}}` placeholders.
    pub body: Value,
    /// Upper bound on the per-call limit that reaches the request template.
    pub top_k: usize,
    /// Explicit path to the array of hits in the reply. `None` searches the
    /// reply for a result array, as the CLI does.
    pub results_path: Option<Vec<String>>,
    /// Field-name candidates for each logical hit field, most specific first.
    pub url_fields: Vec<String>,
    pub title_fields: Vec<String>,
    pub snippet_fields: Vec<String>,
    pub summary_fields: Vec<String>,
    pub published_fields: Vec<String>,
    /// Dot-separated paths to a provider-generated answer, when it has one.
    pub summary_paths: Vec<String>,
    /// Request timeout.
    pub timeout: Duration,
}

/// The search backend registered into [`WebRuntime`](web_contracts::WebRuntime).
pub struct HttpSearchProvider {
    config: HttpSearchConfig,
    client: reqwest::Client,
}

impl HttpSearchProvider {
    pub fn new(config: HttpSearchConfig) -> Result<Self, WebError> {
        if !is_http_url(&config.url) {
            return Err(WebError::new(
                WebErrorCode::InvalidUrl,
                "the search endpoint must be an absolute http(s) URL",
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

    /// The request and reply mapping this provider was assembled with.
    pub fn config(&self) -> &HttpSearchConfig {
        &self.config
    }

    /// Render the body template, substituting the two placeholders.
    fn render_body(&self, query: &str, max_results: Option<usize>) -> Value {
        let limit = max_results
            .unwrap_or(self.config.top_k)
            .min(self.config.top_k);
        substitute(&self.config.body, query, &limit.to_string(), limit)
    }

    /// The rendered request body, for checking placeholder substitution.
    #[cfg(test)]
    pub(crate) fn render_body_for_test(&self, query: &str, max_results: Option<usize>) -> Value {
        self.render_body(query, max_results)
    }

    /// Perform one bounded call against the configured endpoint.
    async fn run(&self, request: &WebSearchRequest) -> Result<WebSearchResult, WebError> {
        let body = self.render_body(&request.query, request.max_results);
        let mut request_builder = self.client.post(&self.config.url);
        for (name, value) in &self.config.headers {
            request_builder = request_builder.header(name.as_str(), value.as_str());
        }
        if !has_header(&self.config.headers, "content-type") {
            request_builder =
                request_builder.header(reqwest::header::CONTENT_TYPE, "application/json");
        }
        if !has_header(&self.config.headers, "accept") {
            request_builder = request_builder.header(reqwest::header::ACCEPT, "application/json");
        }
        let response = request_builder
            .body(serde_json::to_vec(&body).map_err(|_| {
                WebError::new(
                    WebErrorCode::Provider,
                    "the search request body could not be encoded",
                )
            })?)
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
        let shape =
            self.config
                .results_path
                .as_deref()
                .map_or_else(ResponseShape::detect, |path| {
                    ResponseShape::new(path.iter().map(String::as_str))
                        .expect("a configured result path names at least one key")
                });
        let hits = shape.candidates(&reply).into_iter().find(|hits| {
            !extract_hits(
                hits,
                &self.config.url_fields,
                &self.config.title_fields,
                &self.config.snippet_fields,
                &self.config.summary_fields,
                &self.config.published_fields,
            )
            .is_empty()
        });
        let Some(hits) = hits else {
            return Err(WebError::new(
                WebErrorCode::Provider,
                if shape.is_explicit() {
                    "the search endpoint returned no result array at the configured path"
                } else {
                    "the search endpoint returned no parseable search results"
                },
            ));
        };
        let sources = extract_hits(
            hits,
            &self.config.url_fields,
            &self.config.title_fields,
            &self.config.snippet_fields,
            &self.config.summary_fields,
            &self.config.published_fields,
        )
        .into_iter()
        .map(|hit| WebSearchSource {
            url: hit.url,
            title: hit.title,
            snippet: hit.snippet.map(|text| compact(&text, MAX_EXCERPT_CHARS)),
            summary: hit.summary.map(|text| compact(&text, MAX_EXCERPT_CHARS)),
            published_at: hit.published_at,
        })
        .collect();
        Ok(WebSearchResult {
            content: extract_summary(&reply, &self.config.summary_paths),
            sources,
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

impl WebSearchProvider for HttpSearchProvider {
    fn id(&self) -> &str {
        LOCAL_SEARCH_PROVIDER_ID
    }

    fn available(&self) -> bool {
        true
    }

    fn search(&self, request: WebSearchRequest) -> web_contracts::WebSearchFuture<'_> {
        Box::pin(async move { self.run(&request).await })
    }
}

/// Replace every placeholder in `template`. A placeholder may occupy a whole
/// string value or appear inside a longer one.
fn substitute(template: &Value, query: &str, limit: &str, limit_number: usize) -> Value {
    match template {
        // A numeric placeholder that occupies a whole value stays a JSON
        // number, which is the type the CLI sends for `topK`.
        Value::String(text) if text == "{{limit_number}}" => Value::Number(limit_number.into()),
        Value::String(text) => Value::String(
            text.replace("{{query}}", query)
                .replace("{{limit_number}}", &limit_number.to_string())
                .replace("{{limit}}", limit),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| substitute(item, query, limit, limit_number))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), substitute(value, query, limit, limit_number)))
                .collect::<Map<String, Value>>(),
        ),
        other => other.clone(),
    }
}

/// Whether the configured headers already name `target`, case-insensitively.
fn has_header(headers: &[(String, String)], target: &str) -> bool {
    headers
        .iter()
        .any(|(name, _)| name.trim().eq_ignore_ascii_case(target))
}

async fn read_bounded(response: reqwest::Response) -> Result<Vec<u8>, WebError> {
    let too_large = || {
        WebError::new(
            WebErrorCode::TooLarge,
            format!("the search reply exceeds the maximum of {MAX_RESPONSE_BYTES} bytes"),
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let mut response = response;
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

//! Request, result and provider vocabulary of the web access seam.

/// What one search-capable backend is asked to search.
#[derive(Clone, Debug, PartialEq)]
pub struct WebSearchRequest {
    pub query: String,
    /// Upper bound on returned sources. The runtime enforces it after the provider returns.
    pub max_results: Option<usize>,
}

/// One citeable source. Only `url` is mandatory: providers that cannot supply a
/// field leave it absent instead of inventing a value.
#[derive(Clone, Debug, PartialEq)]
pub struct WebSearchSource {
    pub url: String,
    pub title: Option<String>,
    /// Short excerpt suited to display.
    pub snippet: Option<String>,
    /// Longer excerpt suited to model reading; consumers bound its length.
    pub summary: Option<String>,
    /// Publication or crawl time as a provider-supplied ISO-8601 string.
    pub published_at: Option<String>,
}

/// Normalized search outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct WebSearchResult {
    /// Provider-generated answer or summary, when the backend produces one.
    pub content: Option<String>,
    /// Citeable sources, already truncated to the request's `max_results`.
    pub sources: Vec<WebSearchSource>,
    /// True when the runtime cut `sources` down to `max_results`.
    pub truncated: bool,
}

/// What one fetch-capable backend is asked to retrieve. Timeouts are
/// deployment policy held by the provider, never a model argument.
#[derive(Clone, Debug, PartialEq)]
pub struct WebFetchRequest {
    pub url: String,
}

/// The decoded body of a fetched resource, classified by content kind.
#[derive(Clone, Debug, PartialEq)]
pub enum WebFetchBody {
    Html { content: String },
    Text { content: String },
}

/// Normalized fetch outcome. A successful network fetch of a non-2xx response
/// is a result, not an error.
#[derive(Clone, Debug, PartialEq)]
pub struct WebFetchResult {
    /// The final URL after allowed redirects.
    pub url: String,
    pub status_code: u16,
    pub body: WebFetchBody,
    /// True when the provider capped the decoded body.
    pub truncated: bool,
}

/// Typed web error with a machine-routable code.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct WebError {
    pub code: WebErrorCode,
    pub message: String,
}

impl WebError {
    pub fn new(code: WebErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebErrorCode {
    /// No provider can serve the request.
    Unavailable,
    /// The request names a provider that is not registered.
    ConfiguredProviderMissing,
    /// The request names a provider that is registered but not usable.
    ConfiguredProviderUnavailable,
    /// Several providers are usable and none was selected.
    Ambiguous,
    /// The operation was cancelled.
    Cancelled,
    /// The provider failed while serving the request.
    Provider,
    /// The URL is malformed or uses an unsupported scheme.
    InvalidUrl,
    /// The URL is refused by policy.
    BlockedUrl,
    /// The redirect could not be followed.
    Redirect,
    /// The response exceeded a size limit.
    TooLarge,
    /// The response body could not be decoded.
    UnsupportedContentType,
}

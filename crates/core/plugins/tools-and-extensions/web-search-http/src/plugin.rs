//! Cordis adapter: registers the HTTP search provider into the web seam. The
//! endpoint settings come from the host or from the `WEB_SEARCH_API_*`
//! environment variables shared with the CLI.

use crate::{HttpSearchConfig, HttpSearchProvider};
use cordis_plugin_sdk::{
    Context, DisposeReport, FiberHandle, InjectSpec, Plugin, PluginRunContext,
};
use serde_json::Value;
use std::{convert::Infallible, io, sync::Arc, time::Duration};
use web_contracts::WebRuntime;

/// Environment variables shared with the CLI. `WEB_SEARCH_API_URL` enables the
/// provider; the rest are optional.
pub const ENV_URL: &str = "WEB_SEARCH_API_URL";
pub const ENV_KEY: &str = "WEB_SEARCH_API_KEY";
pub const ENV_HEADERS: &str = "WEB_SEARCH_API_HEADERS";
pub const ENV_TOP_K: &str = "WEB_SEARCH_API_TOP_K";
pub const ENV_TIMEOUT_MS: &str = "WEB_SEARCH_API_TIMEOUT_MS";
/// Environment variables that name the request and reply mapping. Each is a
/// comma-separated list; absent variables keep the portable defaults below.
pub const ENV_BODY: &str = "WEB_SEARCH_API_BODY";
pub const ENV_RESULTS_PATH: &str = "WEB_SEARCH_API_RESULTS_PATH";
pub const ENV_FIELD_PREFIX: &str = "WEB_SEARCH_API_FIELD_";

/// Default upper bound on returned sources when the caller names none.
pub const DEFAULT_TOP_K: usize = 10;
/// Default request timeout.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Trusted host-supplied configuration.
#[derive(Clone, Debug)]
pub struct WebSearchHttpConfig {
    /// Resolved request and reply mapping. `None` leaves the provider unmounted.
    pub settings: Option<WebSearchHttpSettings>,
}

/// One search endpoint's request and reply mapping.
#[derive(Clone, Debug)]
pub struct WebSearchHttpSettings {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    /// Upper bound on `{{limit}}`, from `WEB_SEARCH_API_TOP_K`.
    pub top_k: usize,
    /// Explicit path to the result array. `None` searches the reply.
    pub results_path: Option<Vec<String>>,
    pub url_fields: Vec<String>,
    pub title_fields: Vec<String>,
    pub snippet_fields: Vec<String>,
    pub summary_fields: Vec<String>,
    pub published_fields: Vec<String>,
    pub summary_paths: Vec<String>,
    pub timeout: Duration,
}

/// An unusable `WEB_SEARCH_API_*` value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebSearchHttpError {
    #[error("{variable} must be a positive integer")]
    NotPositive { variable: &'static str },
    #[error("{variable} must be a JSON object of strings")]
    BadHeaders { variable: &'static str },
    #[error("{variable} must be a JSON object")]
    BadBody { variable: &'static str },
    #[error("{variable} must name at least one object key")]
    BadPath { variable: &'static str },
}

impl From<WebSearchHttpError> for io::Error {
    fn from(error: WebSearchHttpError) -> Self {
        io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
    }
}

/// Whether the environment names a search endpoint.
pub fn is_configured() -> bool {
    std::env::var(ENV_URL).is_ok_and(|value| !value.trim().is_empty())
}

/// Resolve the `WEB_SEARCH_API_*` environment variables into settings.
pub fn from_env() -> Result<Option<WebSearchHttpSettings>, WebSearchHttpError> {
    resolve(|name| std::env::var(name).ok())
}

/// Resolve settings from a variable source. `Ok(None)` means no endpoint is
/// configured and the provider stays unmounted.
fn resolve(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<WebSearchHttpSettings>, WebSearchHttpError> {
    let Some(url) = non_blank(lookup(ENV_URL)) else {
        return Ok(None);
    };
    let headers = parse_headers(lookup(ENV_HEADERS).as_deref(), ENV_HEADERS)?;
    let headers = with_authorization(headers, non_blank(lookup(ENV_KEY)));
    let timeout_ms = positive_env(
        ENV_TIMEOUT_MS,
        lookup(ENV_TIMEOUT_MS).as_deref(),
        u64::try_from(DEFAULT_TIMEOUT.as_millis()).unwrap_or(u64::MAX),
    )?;
    let top_k = positive_env(
        ENV_TOP_K,
        lookup(ENV_TOP_K).as_deref(),
        u64::try_from(DEFAULT_TOP_K).unwrap_or(u64::MAX),
    )?;
    let body = match non_blank(lookup(ENV_BODY)) {
        Some(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .filter(Value::is_object)
            .ok_or(WebSearchHttpError::BadBody { variable: ENV_BODY })?,
        None => default_body(),
    };
    // Without an explicit path the reply is searched for a result array.
    let results_path = split_path(lookup(ENV_RESULTS_PATH).as_deref());
    let field = |suffix: &str, defaults: &[&str]| -> Vec<String> {
        lookup(&format!("{ENV_FIELD_PREFIX}{suffix}"))
            .filter(|value| !value.trim().is_empty())
            .map(|value| split_list(&value))
            .unwrap_or_else(|| defaults.iter().map(|name| (*name).to_owned()).collect())
    };
    Ok(Some(WebSearchHttpSettings {
        url,
        headers,
        body,
        top_k: usize::try_from(top_k).unwrap_or(usize::MAX),
        results_path,
        url_fields: field("URL", &["url", "link", "href"]),
        title_fields: field("TITLE", &["title", "name"]),
        snippet_fields: field("SNIPPET", &["snippet", "description", "summary"]),
        summary_fields: field("SUMMARY", &["rawContent", "content", "passage"]),
        published_fields: field("PUBLISHED_AT", &["published_at", "date", "publishedTime"]),
        summary_paths: vec![],
        timeout: Duration::from_millis(timeout_ms),
    }))
}

/// The CLI-compatible request body. `size` and `topK` both carry the per-call
/// limit, as a string and a number, because search APIs differ in which
/// spelling they read; each request substitutes both placeholders.
fn default_body() -> Value {
    serde_json::json!({
        "q": "{{query}}",
        "scope": "webpage",
        "includeSummary": false,
        "size": "{{limit}}",
        "topK": "{{limit_number}}",
        "includeRawContent": true,
        "conciseSnippet": false,
    })
}

/// Add the CLI-compatible bearer header unless the caller supplied authorization.
fn with_authorization(
    mut headers: Vec<(String, String)>,
    api_key: Option<String>,
) -> Vec<(String, String)> {
    if let Some(api_key) = api_key {
        let has_authorization = headers
            .iter()
            .any(|(name, _)| name.trim().eq_ignore_ascii_case("authorization"));
        if !has_authorization {
            headers.push(("Authorization".into(), format!("Bearer {api_key}")));
        }
    }
    headers
}

/// Parse a JSON object of header names to string values.
fn parse_headers(
    raw: Option<&str>,
    variable: &'static str,
) -> Result<Vec<(String, String)>, WebSearchHttpError> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(Vec::new());
    };
    let parsed: Value =
        serde_json::from_str(raw).map_err(|_| WebSearchHttpError::BadHeaders { variable })?;
    let Some(object) = parsed.as_object() else {
        return Err(WebSearchHttpError::BadHeaders { variable });
    };
    let mut headers = Vec::with_capacity(object.len());
    for (name, value) in object {
        let value = value
            .as_str()
            .ok_or(WebSearchHttpError::BadHeaders { variable })?;
        if name.trim().is_empty() {
            return Err(WebSearchHttpError::BadHeaders { variable });
        }
        headers.push((name.clone(), value.to_owned()));
    }
    Ok(headers)
}

/// A positive integer variable, or `fallback` when it is absent.
fn positive_env(
    variable: &'static str,
    raw: Option<&str>,
    fallback: u64,
) -> Result<u64, WebSearchHttpError> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(fallback);
    };
    match raw.parse::<u64>() {
        Ok(value) if value > 0 => Ok(value),
        _ => Err(WebSearchHttpError::NotPositive { variable }),
    }
}

/// Split a dot-separated object path into its keys.
fn split_path(raw: Option<&str>) -> Option<Vec<String>> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let path: Vec<String> = raw
        .split('.')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
        .collect();
    (!path.is_empty()).then_some(path)
}

/// Split a comma-separated field list.
fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A trimmed, non-blank string.
fn non_blank(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Registers the HTTP search provider with [`WebRuntime`].
pub struct WebSearchHttpPlugin;

impl Plugin for WebSearchHttpPlugin {
    type Config = WebSearchHttpConfig;
    type Input = Result<Option<WebSearchHttpSettings>, WebSearchHttpError>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Ok(config.settings))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().require::<WebRuntime>()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        let settings = input.clone().map_err(io::Error::other)?;
        let Some(settings) = settings else {
            return Ok(());
        };
        let runtime = context
            .service_snapshot::<WebRuntime>()
            .map_err(io::Error::other)?;
        let provider = Arc::new(
            HttpSearchProvider::new(HttpSearchConfig {
                url: settings.url,
                headers: settings.headers,
                body: settings.body,
                top_k: settings.top_k,
                results_path: settings.results_path,
                url_fields: settings.url_fields,
                title_fields: settings.title_fields,
                snippet_fields: settings.snippet_fields,
                summary_fields: settings.summary_fields,
                published_fields: settings.published_fields,
                summary_paths: settings.summary_paths,
                timeout: settings.timeout,
            })
            .map_err(io::Error::other)?,
        );
        let registration = runtime
            .register_search(provider)
            .map_err(io::Error::other)?;
        // The registration is owned by this fiber: retiring the fiber drops the
        // receipt, which removes the provider from the seam.
        context
            .defer("web-search-http", move || async move {
                drop(registration);
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// Assembly entry for this L2 plugin: mounts its components on the host context.
pub struct Factory;

/// One successful assembly. Dropping or deactivating it withdraws that assembly.
pub struct Activation {
    handle: FiberHandle,
}

impl Factory {
    /// The logical plugin descriptor published in the core plugin catalog.
    pub fn descriptor(
        &self,
    ) -> &'static core_contracts::plugin_descriptor::LogicalPluginDescriptor {
        crate::DESCRIPTOR
    }

    /// Reject accidental cross-L2 assembly. This is a wiring check, not an authorization credential.
    pub async fn activate<P: Plugin>(
        &self,
        context: &Context,
        component: P,
        config: P::Config,
    ) -> io::Result<Activation> {
        let source = std::any::type_name::<P>()
            .split("::")
            .next()
            .unwrap_or_default();
        if crate::DESCRIPTOR.crate_name != Some(source) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "component belongs to another logical plugin",
            ));
        }
        let handle = context
            .plugin(component, config)
            .await
            .map_err(io::Error::other)?;
        Ok(Activation { handle })
    }
}

impl Activation {
    /// The fiber handle of the mounted assembly, for host-wide draining and observation.
    pub fn fiber(&self) -> &FiberHandle {
        &self.handle
    }

    /// Withdraws the assembly and returns the Cordis dispose report.
    pub async fn deactivate(self) -> io::Result<DisposeReport> {
        self.handle.dispose().await.map_err(io::Error::other)
    }
}

#[cfg(test)]
#[path = "../tests/unit/settings.rs"]
mod tests;

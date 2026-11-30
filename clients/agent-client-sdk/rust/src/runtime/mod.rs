mod response;
mod sse;
mod transport;

pub use response::{Data, FetchClient, Fields, FieldsResponse, ResponseStyle};
pub use sse::{CancellationToken, EventData, EventStream, SseOptions};
pub use transport::{Transport, TransportBody, TransportError};

use bytes::Bytes;
use http::{HeaderValue, Method, Request, StatusCode, Uri, header};
use http_body_util::BodyExt;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env,
    sync::{Arc, Mutex},
};
use url::Url;

#[derive(Clone)]
pub enum Directory {
    Fixed(String),
    Dynamic(Arc<dyn Fn() -> String + Send + Sync>),
}

/// Options for a versioned SDK client factory.
#[derive(Clone)]
pub struct ClientOptions {
    pub base_url: String,
    pub auth_token: Option<String>,
    pub directory: Option<Directory>,
    pub app_id: String,
    pub api_key: String,
    pub throw_on_error: bool,
    pub fetch: Option<Arc<dyn Transport>>,
}

impl ClientOptions {
    pub fn new(
        base_url: impl Into<String>,
        app_id: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            auth_token: None,
            directory: None,
            app_id: app_id.into(),
            api_key: api_key.into(),
            throw_on_error: true,
            fetch: None,
        }
    }
}

static CREDENTIAL_DEFAULTS: Mutex<Option<crate::ClientCredentials>> = Mutex::new(None);

/// Sets or clears process-wide defaults used by the v2 factory.
pub fn set_client_credential_defaults(defaults: Option<crate::ClientCredentials>) {
    if let Ok(mut current) = CREDENTIAL_DEFAULTS.lock() {
        *current = defaults;
    }
}

pub(crate) fn resolve_v2_credentials(options: &mut ClientOptions) {
    if !options.app_id.is_empty() && !options.api_key.is_empty() {
        return;
    }
    let global = CREDENTIAL_DEFAULTS
        .lock()
        .ok()
        .and_then(|defaults| defaults.clone());
    if options.app_id.is_empty() {
        options.app_id = credential_default(
            option_env!("SDK_APP_ID"),
            global.as_ref().map(|value| value.app_id.as_str()),
            "SDK_APP_ID",
            "com.huawei.devmind.codebot.apibot",
        );
    }
    if options.api_key.is_empty() {
        options.api_key = credential_default(
            None,
            global.as_ref().map(|value| value.api_key.as_str()),
            "SDK_API_KEY",
            "fake-api-key",
        );
    }
}

fn credential_default(
    built_in: Option<&str>,
    global: Option<&str>,
    variable: &str,
    fallback: &str,
) -> String {
    built_in
        .filter(|value| !value.is_empty())
        .or_else(|| global.filter(|value| !value.is_empty()))
        .map(str::to_owned)
        .or_else(|| env::var(variable).ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| fallback.to_owned())
}

/// The shared SDK error format returned by the server and HTTP plugins.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ErrorBody {
    pub code: String,
    pub error_code: Option<String>,
    pub message: String,
    pub details: Option<Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    #[error("Invalid SDK configuration or request: {0}")]
    InvalidInput(&'static str),
    #[error("Could not initialize HTTP transport")]
    TransportSetup(#[source] std::io::Error),
    #[error("HTTP request failed")]
    Transport(#[source] TransportError),
    #[error("SDK admission rejected: {message}")]
    Admission {
        message: String,
        error_code: Option<String>,
    },
    #[error("Failed to read HTTP response")]
    Body(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Invalid JSON")]
    Json(#[from] serde_json::Error),
    #[error("HTTP {status}: {}", envelope.error.message)]
    Api {
        status: StatusCode,
        envelope: Box<ErrorEnvelope>,
    },
    #[error("Unexpected HTTP status {0}")]
    HttpStatus(StatusCode),
    #[error("SSE replay cursor expired. Refresh the snapshot before resubscribing")]
    SseCursorExpired,
    #[error("SSE frame exceeds the configured limit of {0} bytes")]
    SseFrameTooLarge(usize),
    /// An HTTP error whose body uses a format other than the shared error envelope.
    #[error("HTTP {status}")]
    HttpResponse { status: StatusCode, body: Bytes },
    #[error("Expected an SSE response")]
    UnexpectedStream,
}

#[derive(Clone)]
pub(crate) struct Client {
    http: Arc<dyn Transport>,
    base_url: Url,
    version: u8,
    throw_on_error: bool,
    token: Option<HeaderValue>,
    app_id: HeaderValue,
    directory: Option<Directory>,
}

#[derive(Clone)]
pub(crate) struct PreparedRequest {
    method: Method,
    uri: Uri,
    body: Option<Bytes>,
    stream: bool,
    close: bool,
}

impl Client {
    pub(crate) fn new(version: u8, options: ClientOptions) -> Result<Self, SdkError> {
        let mut base_url =
            Url::parse(&options.base_url).map_err(|_| SdkError::InvalidInput("base URL"))?;
        if !matches!(base_url.scheme(), "http" | "https")
            || base_url.host().is_none()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
        {
            return Err(SdkError::InvalidInput("base URL"));
        }
        let prefix = format!("/api/v{version}");
        let base = base_url.path().trim_end_matches('/');
        if !base.ends_with(&prefix) {
            if base.ends_with("/api/v1") || base.ends_with("/api/v2") {
                return Err(SdkError::InvalidInput("base URL API version"));
            }
            let path = format!("{base}{prefix}");
            base_url.set_path(&path);
        }
        let token = options
            .auth_token
            .filter(|token| !token.is_empty())
            .map(|token| {
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| SdkError::InvalidInput("Bearer token"))?;
                value.set_sensitive(true);
                Ok::<_, SdkError>(value)
            })
            .transpose()?;
        let app_id =
            HeaderValue::from_str(&options.app_id).map_err(|_| SdkError::InvalidInput("app ID"))?;
        let http = match options.fetch {
            Some(transport) => transport,
            None => Arc::new(transport::HyperTransport::new(
                base_url.scheme() == "https",
            )?),
        };
        Ok(Self {
            http,
            base_url,
            version,
            throw_on_error: options.throw_on_error,
            token,
            app_id,
            directory: options.directory,
        })
    }

    pub(crate) fn request<P: Serialize, Q: Serialize, B: Serialize>(
        &self,
        method: Method,
        template: &str,
        path: Option<P>,
        query: Option<Q>,
        body: Option<B>,
        stream: bool,
    ) -> Result<PreparedRequest, SdkError> {
        let path = path.map(serde_json::to_value).transpose()?;
        let path = render_path(template, path.as_ref())?;
        let query = query.map(serde_json::to_value).transpose()?;
        let query = self.render_query(template, query.as_ref())?;
        let mut url = format!("{}{path}", self.base_url.as_str().trim_end_matches('/'));
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        Ok(PreparedRequest {
            method,
            uri: url
                .parse()
                .map_err(|_| SdkError::InvalidInput("request URI"))?,
            body: body
                .map(|value| serde_json::to_vec(&value))
                .transpose()?
                .map(Bytes::from),
            stream,
            close: self.version == 2 && !stream && !is_long_request(template),
        })
    }

    fn render_query(&self, template: &str, query: Option<&Value>) -> Result<String, SdkError> {
        let mut encoded = form_urlencoded::Serializer::new(String::new());
        let mut explicit_directory = false;
        if let Some(query) = query {
            let query = query
                .as_object()
                .ok_or(SdkError::InvalidInput("query parameters"))?;
            for (name, value) in query {
                if value.is_null() {
                    continue;
                }
                explicit_directory |= name == "directory";
                if let Value::Array(items) = value {
                    for value in items {
                        encoded.append_pair(name, &parameter(value)?);
                    }
                } else {
                    encoded.append_pair(name, &parameter(value)?);
                }
            }
        }
        if !explicit_directory
            && directory_route(self.version, template)
            && let Some(directory) = &self.directory
        {
            match directory {
                Directory::Fixed(path) => encoded.append_pair("directory", path),
                Directory::Dynamic(path) => encoded.append_pair("directory", &path()),
            };
        }
        Ok(encoded.finish())
    }

    async fn send(
        &self,
        request: &PreparedRequest,
        last_id: Option<&str>,
    ) -> Result<TransportBody, SdkError> {
        let response = self.send_http(request, last_id).await?;
        let status = response.status();
        if !status.is_success() {
            if status == StatusCode::CONFLICT && last_id.is_some() {
                return Err(SdkError::SseCursorExpired);
            }
            return Err(SdkError::HttpStatus(status));
        }
        if request.stream
            && !response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| {
                    value
                        .split(';')
                        .next()
                        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/event-stream"))
                })
        {
            return Err(SdkError::UnexpectedStream);
        }
        Ok(response.into_body())
    }

    async fn send_http(
        &self,
        request: &PreparedRequest,
        last_id: Option<&str>,
    ) -> Result<http::Response<TransportBody>, SdkError> {
        let outbound = self.build_request(request, last_id)?;
        self.http.send(outbound).await.map_err(SdkError::Transport)
    }

    fn build_request(
        &self,
        request: &PreparedRequest,
        last_id: Option<&str>,
    ) -> Result<Request<Bytes>, SdkError> {
        let mut builder = Request::builder()
            .method(request.method.clone())
            .uri(request.uri.clone())
            .header(
                header::USER_AGENT,
                concat!("codeagent-sdk/", env!("CARGO_PKG_VERSION")),
            )
            .header(
                header::ACCEPT,
                if request.stream {
                    "text/event-stream"
                } else {
                    "application/json"
                },
            );
        if let Some(value) = &self.token {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        if !self.app_id.is_empty() {
            builder = builder.header("x-app-id", &self.app_id);
        }
        if request.close {
            builder = builder.header(header::CONNECTION, "close");
        }
        if request.body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        if let Some(last_id) = last_id.filter(|value| !value.is_empty()) {
            builder = builder.header("Last-Event-ID", last_id);
        }
        let request_body = request.body.clone().unwrap_or_default();
        builder
            .body(request_body)
            .map_err(|_| SdkError::InvalidInput("HTTP headers"))
    }

    pub(crate) async fn health_status(&self) -> Result<StatusCode, SdkError> {
        let request = self.request(
            Method::GET,
            "/global/health",
            None::<()>,
            None::<()>,
            None::<()>,
            false,
        )?;
        Ok(self.send_http(&request, None).await?.status())
    }

    pub(crate) async fn shutdown(&self) -> Result<(), SdkError> {
        #[cfg(windows)]
        let (path, body) = ("/status/stop", Some(serde_json::json!({"confirm": true})));
        #[cfg(not(windows))]
        let (path, body) = ("/server/shutdown", None::<Value>);
        let request = self.request(Method::POST, path, None::<()>, None::<()>, body, false)?;
        let status = self.send_http(&request, None).await?.status();
        if !status.is_success() {
            return Err(SdkError::HttpStatus(status));
        }
        Ok(())
    }

    pub(crate) async fn operation<T, S: ResponseStyle>(
        &self,
        request: PreparedRequest,
        decode: impl FnOnce(&[u8]) -> Result<T, SdkError>,
    ) -> Result<S::Output<T>, SdkError> {
        let request = self.build_request(&request, None)?;
        let response = self
            .http
            .send(request.clone())
            .await
            .map_err(SdkError::Transport)?;
        let (parts, body) = response.into_parts();
        let body = body.collect().await.map_err(SdkError::Body)?.to_bytes();
        let response = http::Response::from_parts(parts, body);
        let status = response.status();
        let result = if status.is_success() {
            Ok(decode(response.body())?)
        } else {
            let error = match serde_json::from_slice(response.body()) {
                Ok(envelope) => SdkError::Api {
                    status,
                    envelope: Box::new(envelope),
                },
                Err(_) => SdkError::HttpResponse {
                    status,
                    body: response.body().clone(),
                },
            };
            if self.throw_on_error {
                return Err(error);
            }
            Err(error)
        };
        S::output(result, request, response)
    }
}

const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn render_path(template: &str, params: Option<&Value>) -> Result<String, SdkError> {
    let mut path = String::new();
    let mut rest = template;
    while let Some((prefix, tail)) = rest.split_once('{') {
        path.push_str(prefix);
        let (name, suffix) = tail
            .split_once('}')
            .ok_or(SdkError::InvalidInput("path template"))?;
        let value = params
            .and_then(|params| params.get(name))
            .ok_or(SdkError::InvalidInput("missing path parameter"))?;
        let value = parameter(value)?;
        if matches!(value.as_str(), "" | "." | "..") {
            return Err(SdkError::InvalidInput("invalid path parameter"));
        }
        path.extend(utf8_percent_encode(&value, PATH_SEGMENT));
        rest = suffix;
    }
    path.push_str(rest);
    Ok(path)
}

fn parameter(value: &Value) -> Result<String, SdkError> {
    match value {
        Value::String(value) => Ok(value.clone()),
        Value::Bool(_) | Value::Number(_) => Ok(value.to_string()),
        _ => Err(SdkError::InvalidInput("non-scalar parameter")),
    }
}

fn directory_route(version: u8, template: &str) -> bool {
    let parts: Vec<_> = template.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["file" | "find" | "provider" | "config" | "mcp" | "agent" | "command" | "skill"] => true,
        ["file", "content" | "status"]
        | ["find", "file" | "symbol"]
        | ["vcs", "status" | "diff" | "apply"]
        | ["vcs", "diff", "raw"]
        | ["provider", "auth"]
        | ["provider", _, "oauth", "authorize" | "callback"]
        | ["config", "providers"]
        | ["mcp", _]
        | ["mcp", _, "auth" | "connect" | "disconnect"]
        | ["mcp", _, "auth", "callback" | "authenticate"]
        | ["agent" | "command", _]
        | ["agent" | "command", _, _]
        | ["skill", _] => true,
        ["hooks" | "plugin" | "session"] | ["plugin" | "session", _] => version == 2,
        _ => false,
    }
}

fn is_long_request(template: &str) -> bool {
    let mut parts = template.trim_start_matches('/').split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (
            Some("session"),
            Some(_),
            Some("command" | "diff" | "working-tree-diff" | "turn-diffs"),
            None
        )
    )
}

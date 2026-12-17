mod call;
pub use call::CallArgs;
mod response;
mod sse;
mod sse_progress;
mod transport;

pub use response::{Data, FetchClient, Fields, FieldsResponse, ResponseStyle};
pub use sse::{CancellationToken, EventData, EventStream, SseOptions};
pub use sse_progress::{CursorEventStream, EventFrame, FrameAcknowledgement, SseProgress};
pub use transport::{Transport, TransportBody, TransportError};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Uri, header};
use http_body_util::BodyExt;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env,
    future::{Future, pending},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use url::Url;

/// Rewrites the outbound request after the client headers have been applied.
pub type RequestInterceptor =
    Arc<dyn Fn(Request<Bytes>) -> Result<Request<Bytes>, SdkError> + Send + Sync>;
/// Receives status, headers and the unconsumed body as soon as headers arrive.
pub type ResponseInterceptor = Arc<
    dyn Fn(Response<TransportBody>, &Request<Bytes>) -> Result<Response<TransportBody>, SdkError>
        + Send
        + Sync,
>;
/// Observes or replaces an error together with the best available response and request context.
pub type ErrorInterceptor = Arc<
    dyn Fn(SdkError, Option<&Response<Bytes>>, Option<&Request<Bytes>>) -> SdkError + Send + Sync,
>;
/// Validates the final outbound request after request interceptors have run.
pub type RequestValidator = Arc<dyn Fn(&Request<Bytes>) -> Result<(), SdkError> + Send + Sync>;
/// Validates the parsed JSON payload before transformation.
pub type ResponseValidator = Arc<dyn Fn(&Value) -> Result<(), SdkError> + Send + Sync>;
/// Transforms validated JSON before typed deserialization.
pub type ResponseTransformer = Arc<dyn Fn(Value) -> Result<Value, SdkError> + Send + Sync>;

/// An ordered, ejectable interceptor list, mirroring the TypeScript
/// `createInterceptors()` container. Ids stay stable across `eject` calls and
/// restart at zero after `clear`.
#[derive(Clone)]
pub struct InterceptorSet<T> {
    slots: Arc<Mutex<Vec<Option<T>>>>,
}

impl<T> Default for InterceptorSet<T> {
    fn default() -> Self {
        Self {
            slots: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl<T> InterceptorSet<T> {
    /// Removes every registered interceptor.
    pub fn clear(&self) {
        self.slots.lock().expect("interceptor lock").clear();
    }

    /// Number of currently registered interceptors.
    pub fn len(&self) -> usize {
        self.slots
            .lock()
            .expect("interceptor lock")
            .iter()
            .flatten()
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T: Clone> InterceptorSet<T> {
    /// Registers an interceptor and returns its stable id.
    pub fn r#use(&self, interceptor: T) -> usize {
        let mut slots = self.slots.lock().expect("interceptor lock");
        slots.push(Some(interceptor));
        slots.len() - 1
    }

    /// Removes the interceptor registered under `id`, if any.
    pub fn eject(&self, id: usize) {
        if let Some(slot) = self.slots.lock().expect("interceptor lock").get_mut(id) {
            *slot = None;
        }
    }

    /// Returns whether `id` refers to a currently registered interceptor.
    pub fn exists(&self, id: usize) -> bool {
        self.slots
            .lock()
            .expect("interceptor lock")
            .get(id)
            .is_some_and(Option::is_some)
    }

    /// Replaces the interceptor registered under `id` when it is still present.
    pub fn update(&self, id: usize, interceptor: T) {
        let mut slots = self.slots.lock().expect("interceptor lock");
        if slots.get(id).is_some_and(Option::is_some) {
            slots[id] = Some(interceptor);
        }
    }

    fn snapshot(&self) -> Vec<T> {
        self.slots
            .lock()
            .expect("interceptor lock")
            .iter()
            .flatten()
            .cloned()
            .collect()
    }
}

/// Interceptor hooks shared by every client built from the same options.
/// Registering on a live client affects all clones of that client.
#[derive(Clone, Default)]
pub struct Interceptors {
    /// Runs after the client headers are applied and before the request is sent.
    pub request: InterceptorSet<RequestInterceptor>,
    /// Runs when response headers arrive, including SSE handshakes.
    pub response: InterceptorSet<ResponseInterceptor>,
    /// Runs whenever the client produces an error, before it is thrown or
    /// wrapped in a `FieldsResponse` envelope.
    pub error: InterceptorSet<ErrorInterceptor>,
}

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
    /// Total time allowed for ordinary HTTP headers and body. Defaults to no deadline.
    pub timeout: Option<Duration>,
    pub fetch: Option<Arc<dyn Transport>>,
    pub interceptors: Interceptors,
    /// Optional hook validating the final outbound request before it is sent.
    pub request_validator: Option<RequestValidator>,
    /// Validates a successful JSON payload before transformation.
    pub response_validator: Option<ResponseValidator>,
    /// Transforms a validated JSON payload before typed deserialization.
    pub response_transformer: Option<ResponseTransformer>,
}

/// Per-request overrides merged over the client defaults.
#[derive(Clone, Default)]
pub struct RequestOptions {
    /// Headers applied over the client defaults; same-named headers are replaced.
    pub headers: HeaderMap,
    /// Aborts the request while it is in flight or while its body is collected.
    pub cancellation: Option<CancellationToken>,
    /// Overrides the client timeout for this ordinary HTTP request.
    pub timeout: Option<Duration>,
    /// Overrides `ClientOptions.throw_on_error` for this single request.
    pub throw_on_error: Option<bool>,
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
            throw_on_error: false,
            timeout: None,
            fetch: None,
            interceptors: Interceptors::default(),
            request_validator: None,
            response_validator: None,
            response_transformer: None,
        }
    }
}

static CREDENTIAL_DEFAULTS: Mutex<Option<crate::ClientCredentials>> = Mutex::new(None);

/// Sets or clears process-wide defaults used by the credential helpers.
pub fn set_client_credential_defaults(defaults: Option<crate::ClientCredentials>) {
    if let Ok(mut current) = CREDENTIAL_DEFAULTS.lock() {
        *current = defaults;
    }
}

pub fn sdk_app_id() -> String {
    let global = CREDENTIAL_DEFAULTS
        .lock()
        .ok()
        .and_then(|value| value.as_ref().map(|c| c.app_id.clone()));
    credential_default(
        option_env!("SDK_APP_ID"),
        global.as_deref(),
        "SDK_APP_ID",
        "com.huawei.devmind.codebot.apibot",
    )
}

pub fn sdk_api_key() -> String {
    let global = CREDENTIAL_DEFAULTS
        .lock()
        .ok()
        .and_then(|value| value.as_ref().map(|c| c.api_key.clone()));
    credential_default(None, global.as_deref(), "SDK_API_KEY", "fake-api-key")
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
    #[error("Request cancelled")]
    Cancelled,
    #[error("HTTP request timed out")]
    Timeout,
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
    /// Recovery reads business-owned state; the SSE snapshot endpoint has been retired.
    #[error(
        "SSE replay cursor expired. Open a fresh subscription and reload business state through its read APIs"
    )]
    SseCursorExpired,
    #[error("SSE cursor belongs to a different event view or journal")]
    SseCursorMismatch,
    #[error("SSE stream requires reconciliation: {0}")]
    SseStreamReset(String),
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
    timeout: Option<Duration>,
    token: Option<HeaderValue>,
    app_id: HeaderValue,
    directory: Option<Directory>,
    interceptors: Interceptors,
    request_validator: Option<RequestValidator>,
    response_validator: Option<ResponseValidator>,
    response_transformer: Option<ResponseTransformer>,
}

#[derive(Clone, Default)]
struct RequestLimits {
    cancellation: Option<CancellationToken>,
    deadline: Option<Instant>,
}

impl RequestLimits {
    async fn next_frame(
        &self,
        body: &mut TransportBody,
    ) -> Result<Option<hyper::body::Frame<Bytes>>, SdkError> {
        self.run(async { body.frame().await.transpose().map_err(SdkError::Body) })
            .await
    }

    async fn run<T>(
        &self,
        operation: impl Future<Output = Result<T, SdkError>>,
    ) -> Result<T, SdkError> {
        if self.deadline.is_none() && self.cancellation.is_none() {
            return operation.await;
        }
        let cancelled = async {
            match &self.cancellation {
                Some(token) => token.cancelled().await,
                None => pending().await,
            }
        };
        let expired = async {
            match self.deadline {
                Some(deadline) if deadline <= Instant::now() => (),
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => Err(SdkError::Cancelled),
            _ = expired => Err(SdkError::Timeout),
            result = operation => result,
        }
    }
}

#[derive(Clone)]
pub(crate) struct PreparedRequest {
    method: Method,
    uri: Uri,
    body: Option<Bytes>,
    stream: bool,
    close: bool,
    headers: HeaderMap,
    limits: RequestLimits,
    throw_on_error: Option<bool>,
}

impl PreparedRequest {
    /// Merges per-request options over the prepared defaults.
    pub(crate) fn apply(&mut self, options: &RequestOptions) {
        self.headers.extend(options.headers.clone());
        if options.cancellation.is_some() {
            self.limits.cancellation = options.cancellation.clone();
        }
        if let Some(timeout) = options.timeout {
            self.limits.deadline = Instant::now().checked_add(timeout);
        }
        if options.throw_on_error.is_some() {
            self.throw_on_error = options.throw_on_error;
        }
    }
}

impl Client {
    pub(crate) fn interceptors(&self) -> &Interceptors {
        &self.interceptors
    }

    pub(crate) fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Builds the full request URL without sending anything. This is a pure
    /// join of base URL, path and query: the `directory` query parameter is
    /// not injected here.
    pub(crate) fn build_url(&self, path: &str, query: Option<&Value>) -> Result<String, SdkError> {
        let query = serialize_query(query)?;
        let mut url = format!("{}{path}", self.base_url.as_str().trim_end_matches('/'));
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        Ok(url)
    }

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
            timeout: options.timeout,
            token,
            app_id,
            directory: options.directory,
            interceptors: options.interceptors,
            request_validator: options.request_validator,
            response_validator: options.response_validator,
            response_transformer: options.response_transformer,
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
        let query = self.render_query(&method, template, query.as_ref())?;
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
            headers: HeaderMap::new(),
            limits: RequestLimits {
                cancellation: None,
                deadline: self
                    .timeout
                    .filter(|_| !stream)
                    .and_then(|timeout| Instant::now().checked_add(timeout)),
            },
            throw_on_error: None,
        })
    }

    fn render_query(
        &self,
        method: &Method,
        template: &str,
        query: Option<&Value>,
    ) -> Result<String, SdkError> {
        let fields = query
            .map(|value| {
                value
                    .as_object()
                    .ok_or(SdkError::InvalidInput("query parameters"))
            })
            .transpose()?;
        let explicit_location = fields.is_some_and(|fields| {
            let present = |key: &str| fields.get(key).is_some_and(|value| !value.is_null());
            present("directory")
                || (method == Method::PATCH && template == "/config" && present("workspace"))
        });
        let mut encoded = serialize_query_pairs(fields)?;
        if !explicit_location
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

    /// Builds the wire request, applies request interceptors, then the
    /// optional request validator.
    async fn send_http(
        &self,
        request: &PreparedRequest,
        last_id: Option<&str>,
    ) -> Result<(Request<Bytes>, Response<TransportBody>), SdkError> {
        let outbound = self.finalize_request(request, last_id)?;
        let mut response = request
            .limits
            .run(async {
                self.http
                    .send(outbound.clone())
                    .await
                    .map_err(SdkError::Transport)
            })
            .await
            .map_err(|error| self.apply_error(error, None, Some(&outbound)))?;
        for interceptor in self.interceptors.response.snapshot() {
            let (parts, body) = response.into_parts();
            let head = Response::from_parts(parts, Bytes::new());
            response = interceptor(head.clone().map(|_| body), &outbound)
                .map_err(|error| self.apply_error(error, Some(&head), Some(&outbound)))?;
        }
        Ok((outbound, response))
    }

    async fn raw_response(
        &self,
        prepared: &PreparedRequest,
        check_status: bool,
    ) -> Result<Response<TransportBody>, SdkError> {
        let (request, response) = self.send_http(prepared, None).await?;
        if check_status && !response.status().is_success() {
            let (parts, mut body) = response.into_parts();
            let mut context = Response::from_parts(parts, Bytes::new());
            // Bound diagnostic payloads even when the peer streams indefinitely.
            const LIMIT: usize = 8192;
            let mut preview = Vec::new();
            while preview.len() < LIMIT {
                let frame = prepared
                    .limits
                    .next_frame(&mut body)
                    .await
                    .map_err(|error| self.apply_error(error, Some(&context), Some(&request)))?;
                let Some(frame) = frame else { break };
                if let Ok(data) = frame.into_data() {
                    preview.extend_from_slice(&data[..data.len().min(LIMIT - preview.len())]);
                }
            }
            *context.body_mut() = Bytes::from(preview);
            return Err(self.apply_error(error_envelope(&context), Some(&context), Some(&request)));
        }
        if prepared.limits.cancellation.is_none()
            && prepared.limits.deadline.is_none()
            && self.interceptors.error.is_empty()
        {
            return Ok(response);
        }
        let limits = prepared.limits.clone();
        let (parts, mut body) = response.into_parts();
        let context = Response::from_parts(parts.clone(), Bytes::new());
        let client = self.clone();
        let frames = async_stream::try_stream! {
            loop {
                let frame = limits.next_frame(&mut body).await
                    .map_err(|error| -> TransportError {
                        Box::new(client.apply_error(error, Some(&context), Some(&request)))
                    })?;
                match frame {
                    Some(frame) => yield frame,
                    None => break,
                }
            }
        };
        let guarded: TransportBody = http_body_util::StreamBody::new(frames).boxed_unsync();
        Ok(Response::from_parts(parts, guarded))
    }

    fn finalize_request(
        &self,
        request: &PreparedRequest,
        last_id: Option<&str>,
    ) -> Result<Request<Bytes>, SdkError> {
        let outbound = self
            .build_request(request, last_id)
            .map_err(|error| self.apply_error(error, None, None))?;
        if let Some(validator) = &self.request_validator {
            validator(&outbound).map_err(|error| self.apply_error(error, None, Some(&outbound)))?;
        }
        Ok(outbound)
    }

    async fn send(
        &self,
        request: &PreparedRequest,
        last_id: Option<&str>,
    ) -> Result<http_body_util::combinators::UnsyncBoxBody<Bytes, SdkError>, SdkError> {
        let (outbound, response) = self.send_http(request, last_id).await?;
        let status = response.status();
        if !status.is_success() {
            let (parts, mut body) = response.into_parts();
            let context = Response::from_parts(parts, Bytes::new());
            let preview = tokio::time::timeout(Duration::from_secs(3), async move {
                let mut preview = Vec::new();
                while preview.len() < 8192 {
                    match body.frame().await {
                        Some(Ok(frame)) => {
                            if let Ok(data) = frame.into_data() {
                                preview.extend_from_slice(
                                    &data[..data.len().min(8192 - preview.len())],
                                );
                            }
                        }
                        _ => break,
                    }
                }
                preview
            })
            .await
            .ok();
            let problem: Option<Value> = preview
                .as_ref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok());
            let error = match (
                status,
                problem
                    .as_ref()
                    .and_then(|problem| problem.get("code"))
                    .and_then(Value::as_str),
            ) {
                (StatusCode::CONFLICT, Some("event_cursor_mismatch")) => {
                    SdkError::SseCursorMismatch
                }
                (StatusCode::CONFLICT, Some("event_history_expired")) => SdkError::SseCursorExpired,
                (StatusCode::CONFLICT, _) if last_id.is_some() => SdkError::SseCursorExpired,
                _ => SdkError::HttpStatus(status),
            };
            return Err(self.apply_error(error, Some(&context), Some(&outbound)));
        }
        if request.stream && !is_event_stream(&response) {
            let context = head_context(response);
            return Err(self.apply_error(
                SdkError::UnexpectedStream,
                Some(&context),
                Some(&outbound),
            ));
        }
        let (parts, body) = response.into_parts();
        let context = Response::from_parts(parts, Bytes::new());
        let client = self.clone();
        Ok(body
            .map_err(move |error| {
                client.apply_error(SdkError::Body(error), Some(&context), Some(&outbound))
            })
            .boxed_unsync())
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
        let mut outbound = builder
            .body(request_body)
            .map_err(|_| SdkError::InvalidInput("HTTP headers"))?;
        // Per-request headers are applied last so they replace client defaults.
        outbound.headers_mut().extend(request.headers.clone());
        for interceptor in self.interceptors.request.snapshot() {
            outbound = interceptor(outbound)?;
        }
        Ok(outbound)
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
        Ok(self.send_http(&request, None).await?.1.status())
    }

    pub(crate) async fn shutdown(&self) -> Result<(), SdkError> {
        // CodeAgentCLI may omit this route. Running::stop still reaps the child
        // after a 404 or timeout, using the platform's process fallback.
        let request = self.request(
            Method::POST,
            "/server/shutdown",
            None::<()>,
            None::<()>,
            None::<()>,
            false,
        )?;
        let status = self.send_http(&request, None).await?.1.status();
        if !status.is_success() {
            return Err(SdkError::HttpStatus(status));
        }
        Ok(())
    }

    pub(crate) async fn operation<T, S: ResponseStyle>(
        &self,
        prepared: PreparedRequest,
        decode: impl FnOnce(&[u8]) -> Result<T, SdkError>,
    ) -> Result<S::Output<T>, SdkError> {
        let (request, response) = self.send_http(&prepared, None).await?;
        let (parts, body) = response.into_parts();
        let mut response = Response::from_parts(parts, Bytes::new());
        *response.body_mut() = prepared
            .limits
            .run(async {
                body.collect()
                    .await
                    .map(|collected| collected.to_bytes())
                    .map_err(SdkError::Body)
            })
            .await
            .map_err(|error| self.apply_error(error, Some(&response), Some(&request)))?;
        let result = if response.status().is_success() {
            decode(response.body())
        } else {
            Err(error_envelope(&response))
        };
        let outcome = match result {
            Ok(data) => Ok(data),
            Err(error) => {
                let error = self.apply_error(error, Some(&response), Some(&request));
                if prepared.throw_on_error.unwrap_or(self.throw_on_error) {
                    return Err(error);
                }
                Err(error)
            }
        };
        S::output(outcome, request, response)
    }

    pub(crate) fn decode_json<T: serde::de::DeserializeOwned>(
        &self,
        bytes: &[u8],
    ) -> Result<T, SdkError> {
        if self.response_validator.is_none() && self.response_transformer.is_none() {
            return Ok(serde_json::from_slice(bytes)?);
        }
        let mut value = serde_json::from_slice(bytes)?;
        if let Some(validate) = &self.response_validator {
            validate(&value)?;
        }
        if let Some(transform) = &self.response_transformer {
            value = transform(value)?;
        }
        Ok(serde_json::from_value(value)?)
    }

    fn apply_error(
        &self,
        error: SdkError,
        response: Option<&Response<Bytes>>,
        request: Option<&Request<Bytes>>,
    ) -> SdkError {
        let mut error = error;
        for interceptor in self.interceptors.error.snapshot() {
            error = interceptor(error, response, request);
        }
        error
    }
}

fn error_envelope(response: &Response<Bytes>) -> SdkError {
    let status = response.status();
    match serde_json::from_slice(response.body()) {
        Ok(envelope) => SdkError::Api {
            status,
            envelope: Box::new(envelope),
        },
        Err(_) => SdkError::HttpResponse {
            status,
            body: response.body().clone(),
        },
    }
}

fn head_context(response: Response<TransportBody>) -> Response<Bytes> {
    let (parts, _) = response.into_parts();
    Response::from_parts(parts, Bytes::new())
}

fn is_event_stream(response: &Response<TransportBody>) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text/event-stream"))
        })
}

/// Serializes query values: scalars directly, arrays as repeated keys and
/// objects in `deepObject` form (`a[b]=v`, one level deep). Directory
/// injection is handled separately by `Client::render_query`.
fn serialize_query(query: Option<&Value>) -> Result<String, SdkError> {
    let fields = query
        .map(|value| {
            value
                .as_object()
                .ok_or(SdkError::InvalidInput("query parameters"))
        })
        .transpose()?;
    Ok(serialize_query_pairs(fields)?.finish())
}

fn serialize_query_pairs(
    fields: Option<&serde_json::Map<String, Value>>,
) -> Result<form_urlencoded::Serializer<'_, String>, SdkError> {
    let mut encoded = form_urlencoded::Serializer::new(String::new());
    if let Some(fields) = fields {
        for (name, value) in fields {
            if value.is_null() {
                continue;
            }
            append_query(&mut encoded, name, value)?;
        }
    }
    Ok(encoded)
}

fn append_query(
    encoded: &mut form_urlencoded::Serializer<String>,
    name: &str,
    value: &Value,
) -> Result<(), SdkError> {
    match value {
        Value::Array(items) => {
            for value in items {
                encoded.append_pair(name, &parameter(value)?);
            }
        }
        Value::Object(fields) => {
            for (field, item) in fields {
                if !item.is_null() {
                    encoded.append_pair(&format!("{name}[{field}]"), &parameter(item)?);
                }
            }
        }
        _ => {
            encoded.append_pair(name, &parameter(value)?);
        }
    }
    Ok(())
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
        [
            "file" | "find" | "vcs" | "provider" | "config" | "mcp" | "agent" | "command" | "skill",
        ] => true,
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
        | ["command", _] => true,
        ["agent" | "skill", _] | ["agent" | "command", _, _] => version == 2,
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

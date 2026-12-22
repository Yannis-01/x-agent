//! 共用 HTTP/SSE 出站传输。路由限定请求的目标、凭据和单次发送。

use crate::https::{GatewayRequestOptions, invalid_gateway_url};
use agent_model_inference_support::{
    observation::{HttpAttemptStage, ModelHttpAttempt, strip_model_trace_headers},
    protocol_failure,
    sse::{STREAM_IDLE_TIMEOUT, SseTimers, body_frames, checked_body, read_bytes, within_call},
};
use bytes::Bytes;
use core_contracts::{CallContext, ErrorCategory, ModelFailure, ModelFailureDetail};
use futures_util::{StreamExt, stream};
use http::{HeaderMap, HeaderValue, Method, Request, Response, Uri, header};
use http_body_util::{Full, Limited};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use model_access_contracts::inference::{
    AttemptFailure, CancellationToken, EncodedRequest, Frame, FrameStream, HttpMethod,
    RawUpstreamError, RetryAdvice, SendFailure, TimerSet, Transport, TransportFuture,
};
use std::{
    future::Future,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use tokio::sync::OnceCell;

mod tls;

#[cfg(test)]
#[path = "../tests/unit/transport/tests.rs"]
mod tests;

pub(crate) const JSON: &str = "application/json";
pub(crate) const EVENT_STREAM: &str = "text/event-stream";
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(1800);
const DEFAULT_NON_STREAM_TIMEOUT: Duration = Duration::from_secs(1800);

pub(crate) fn attempt_timers(
    remaining: Duration,
    streaming: bool,
    (idle, total): (Option<Duration>, Option<Duration>),
) -> TimerSet {
    // 流式请求只继承调用方预算和显式总时限，持续输出不受非流式默认时限影响。
    let default_total = if streaming {
        remaining
    } else {
        DEFAULT_NON_STREAM_TIMEOUT
    };
    let end_to_end = remaining.min(total.unwrap_or(default_total));
    let stream_idle = idle.unwrap_or(STREAM_IDLE_TIMEOUT).min(end_to_end);
    TimerSet {
        connect: CONNECT_TIMEOUT.min(end_to_end),
        first_token: stream_idle,
        stream_idle,
        end_to_end,
    }
}

const ERROR_BODY_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_ERROR_BYTES: usize = 8 * 1024;
pub const HTTPS_MODEL_REQUEST_TARGET: &str =
    agent_model_inference_support::gateway_address::MODEL_GATEWAY_LOG_TARGET;

type HttpsClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

#[derive(Clone)]
pub(crate) enum GatewayClient {
    Https(Arc<OnceCell<HttpsClient>>),
    Http(Client<HttpConnector, Full<Bytes>>),
}

impl GatewayClient {
    pub(crate) async fn request(
        &self,
        mut request: Request<Full<Bytes>>,
        before_send: impl FnOnce() -> Result<(), ErrorCategory>,
    ) -> Result<Response<hyper::body::Incoming>, ModelFailure> {
        strip_model_trace_headers(request.headers_mut());
        let response = match self {
            Self::Https(slot) => {
                let client = shared_client(slot, build_https_client).await?;
                // A route can retire while the platform trust store is being read.
                before_send()?;
                client.request(request).await
            }
            Self::Http(client) => {
                before_send()?;
                client.request(request).await
            }
        };
        response.map_err(|error| connection_failure(&error))
    }
}

// Catalog discovery and inference share a pool per gateway. Failed builds are
// not cached, so a later request can recover after a trust source is repaired.
async fn shared_client(
    slot: &OnceCell<HttpsClient>,
    build: impl FnOnce() -> io::Result<HttpsClient> + Send + 'static,
) -> Result<&HttpsClient, ModelFailure> {
    slot.get_or_try_init(|| async {
        tokio::task::spawn_blocking(build)
            .await
            .map_err(io::Error::other)
            .and_then(|result| result)
            .map_err(|error| {
                agent_telemetry::event!(Warn, "Could not initialize the model gateway TLS client");
                tracing::warn!(
                    target: HTTPS_MODEL_REQUEST_TARGET,
                    { "error.type" = ?error.kind() },
                    "Could not initialize the model gateway TLS client"
                );
                ModelFailure::from_detail(ModelFailureDetail::Network)
            })
    })
    .await
}

pub(crate) fn http_client() -> GatewayClient {
    let mut tcp = HttpConnector::new();
    tcp.set_connect_timeout(Some(CONNECT_TIMEOUT));
    GatewayClient::Http(
        Client::builder(TokioExecutor::new())
            .retry_canceled_requests(false)
            .build(tcp),
    )
}

pub(crate) fn https_client() -> GatewayClient {
    GatewayClient::Https(Arc::new(OnceCell::new()))
}

fn build_https_client() -> io::Result<HttpsClient> {
    Ok(https_client_with_config(tls::client_config()?))
}

fn https_client_with_config(config: rustls::ClientConfig) -> HttpsClient {
    let mut tcp = HttpConnector::new();
    tcp.enforce_http(false);
    tcp.set_connect_timeout(Some(CONNECT_TIMEOUT));
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_only()
        .enable_http1()
        .wrap_connector(tcp);
    Client::builder(TokioExecutor::new())
        .retry_canceled_requests(false)
        .build(connector)
}

pub(crate) fn connection_failure(error: &(dyn std::error::Error + 'static)) -> ModelFailure {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
        {
            return ErrorCategory::Timeout.into();
        }
        if let Some(rustls::Error::InvalidCertificate(_)) = error.downcast_ref::<rustls::Error>() {
            agent_telemetry::event!(Warn, "Model gateway TLS certificate verification failed");
            tracing::warn!(
                target: HTTPS_MODEL_REQUEST_TARGET,
                { "error.type" = "invalid_certificate" },
                "Model gateway TLS certificate verification failed"
            );
            break;
        }
        // io::Error::source skips the wrapped error itself.
        cause = match error
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
        {
            Some(inner) => Some(inner),
            None => error.source(),
        };
    }
    agent_model_inference_support::observation::record_send_error(error);
    ModelFailure::from_detail(ModelFailureDetail::Network).with_diagnostics(
        agent_model_inference_support::observation::io_diagnostics(
            core_contracts::ModelFailureStage::Send,
            error,
        ),
    )
}

pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let mut values = headers.get_all(header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().ok().map(Duration::from_secs);
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|time| time.duration_since(now).unwrap_or_default())
}

pub(crate) fn gateway_endpoint(base: &Uri, suffix: &str) -> io::Result<Uri> {
    let path = format!("{}{suffix}", base.path().trim_end_matches('/'));
    let mut parts = base.clone().into_parts();
    parts.path_and_query = Some(path.parse().map_err(|_| invalid_gateway_url())?);
    Uri::from_parts(parts).map_err(|_| invalid_gateway_url())
}

pub(crate) struct HttpTransport {
    pub(crate) debug: agent_model_inference_support::RequestBodyDebug,
    pub(crate) client: GatewayClient,
    pub(crate) base: Option<Uri>,
    pub(crate) endpoint: Uri,
    pub(crate) bearer: HeaderValue,
    pub(crate) request_options: Arc<GatewayRequestOptions>,
    pub(crate) context: CallContext,
    pub(crate) active: Arc<dyn Fn() -> bool + Send + Sync>,
    pub(crate) require_current_route: bool,
    pub(crate) has_model_content: fn(&Frame) -> bool,
    pub(crate) sent: AtomicBool,
    pub(crate) json_fallback: AtomicBool,
}

impl HttpTransport {
    fn check_route(
        &self,
        context: &CallContext,
        signal: &CancellationToken,
    ) -> Result<(), ErrorCategory> {
        if signal.is_cancelled() || context.is_cancelled() {
            return Err(ErrorCategory::Cancelled);
        }
        if Instant::now() >= context.deadline {
            return Err(ErrorCategory::Timeout);
        }
        if !(self.active)() || (self.require_current_route && !context.model_route_still_current())
        {
            return Err(ErrorCategory::Unavailable);
        }
        Ok(())
    }
}

impl HttpTransport {
    pub(crate) fn send_frames<'a>(
        &'a self,
        encoded: EncodedRequest,
        timers: &'a TimerSet,
        signal: &'a CancellationToken,
    ) -> impl Future<Output = Result<(FrameStream, ModelHttpAttempt), SendFailure>> + Send + 'a
    {
        async move {
            self.check_route(&self.context, signal)
                .map_err(local_failure)?;
            if self.sent.swap(true, Ordering::AcqRel) {
                return Err(local_failure(ErrorCategory::Unavailable));
            }
            // before_send 收口：最终编码字节在加入凭据之前同步受理观测；
            // 拒绝（ModelRequestChanged／AuditUnavailable）时零发送。
            // 未设置收口作用域的既有调用方行为不变。
            if let Some(gate) = crate::model_port::wire_gate::current() {
                gate.accept_final_send(&encoded).await.map_err(|terminal| {
                    SendFailure::Normalized(AttemptFailure {
                        terminal,
                        advice: RetryAdvice::default(),
                    })
                })?;
            }
            let streaming = encoded.streaming;
            let request = model_request(
                self.base.as_ref(),
                &self.endpoint,
                &self.bearer,
                &self.request_options,
                encoded,
            )
            .map_err(local_failure)?;
            let sse_timers = SseTimers::from_durations(timers.first_token, timers.stream_idle);
            let mut context = self.context.clone();
            let started = Instant::now();
            if let Some(deadline) = started.checked_add(timers.end_to_end) {
                context.deadline = context.deadline.min(deadline);
            }
            let method = request.method().clone();
            let mut observation = None;
            let response = within_call(&context, async {
                self.debug.record(&request).await;
                sse_timers
                    .wait_for_headers(
                        &context,
                        self.client.request(request, || {
                            self.check_route(&context, signal)?;
                            observation = Some(ModelHttpAttempt::start(&method));
                            Ok(())
                        }),
                    )
                    .await
            })
            .await;
            let response = match response {
                Ok(response) => response,
                Err(failure) => {
                    if let Some(observation) = observation {
                        observation.fail(HttpAttemptStage::Send, failure.category);
                    }
                    return Err(SendFailure::Normalized(AttemptFailure {
                        terminal: failure.into(),
                        advice: RetryAdvice::default(),
                    }));
                }
            };
            let mut observation = observation.expect("response requires a send");
            let status = response.status().as_u16();
            observation.headers(status);
            agent_model_inference_support::observation::record_response(status, streaming);
            if !response.status().is_success() {
                // The body read may time out or be dropped by the outer stream.
                cac_llm_contracts::request_log::observe_attempt(
                    cac_llm_contracts::request_log::AttemptEvent::HttpStatus(status),
                );
                if let Some(wait) = retry_after(response.headers(), SystemTime::now()) {
                    context.report_model_retry_after(wait);
                }
                let headers = response
                    .headers()
                    .iter()
                    .filter(|(name, _)| {
                        matches!(name.as_str(), "request-id" | "x-request-id" | "retry-after")
                            || name.as_str().starts_with("x-ratelimit-")
                    })
                    .filter_map(|(name, value)| {
                        Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
                    })
                    .collect();
                let body = within_call(&context, async {
                    Ok::<_, ErrorCategory>(
                        tokio::time::timeout(
                            ERROR_BODY_TIMEOUT,
                            read_bytes(Limited::new(response.into_body(), MAX_ERROR_BYTES)),
                        )
                        .await
                        .ok()
                        .and_then(Result::ok),
                    )
                })
                .await;
                match &body {
                    Ok(_) => observation.finish(),
                    Err(category) => observation.fail(HttpAttemptStage::Response, *category),
                }
                let body = body.map_err(local_failure)?;
                cac_llm_contracts::request_log::observe_attempt(
                    cac_llm_contracts::request_log::AttemptEvent::HttpError(
                        status,
                        body.as_deref(),
                    ),
                );
                return Err(SendFailure::Raw(RawUpstreamError {
                    status_code: Some(status),
                    headers,
                    body: body.map(|body| body.to_vec()),
                    ..RawUpstreamError::default()
                }));
            }
            // Built-in codecs also support a complete JSON response. Reuse the
            // same response; never replay a prompt or splice partial SSE output.
            let fallback = streaming
                && !self.require_current_route
                && crate::model_events::session_call_active()
                && response
                    .headers()
                    .get_all(header::CONTENT_TYPE)
                    .iter()
                    .count()
                    == 1
                && response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.split(';').next())
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(JSON));
            self.json_fallback.store(fallback, Ordering::Release);
            let accept = if streaming && !fallback {
                EVENT_STREAM
            } else {
                JSON
            };
            let body = match checked_body(response, accept) {
                Ok(body) => body,
                Err(category) => {
                    observation.fail(HttpAttemptStage::Response, category);
                    return Err(local_response_failure(category, status));
                }
            };
            let frames = if streaming && !fallback {
                Box::pin(
                    body_frames(body, context, sse_timers, self.has_model_content)
                        .map(move |frame| frame.map_err(|error| raw_stream_failure(error, status))),
                ) as _
            } else {
                // 网关回退为完整 JSON 时没有 SSE 空闲检测，保留原来的响应体保护。
                if fallback && crate::env_access::timeouts(true).1.is_none() {
                    context.deadline = context.deadline.min(started + DEFAULT_NON_STREAM_TIMEOUT);
                }
                Box::pin(stream::once(async move {
                    within_call(
                        &context,
                        agent_model_inference_support::sse::read_response_bytes(body),
                    )
                    .await
                    .map(|data| Frame {
                        event: None,
                        data: data.to_vec(),
                    })
                    .map_err(|failure| raw_stream_failure(failure, status))
                })) as _
            };
            Ok((
                FrameStream {
                    status_code: Some(status),
                    frames,
                },
                observation,
            ))
        }
    }
}

impl Transport for HttpTransport {
    fn send<'a>(
        &'a self,
        encoded: EncodedRequest,
        timers: &'a TimerSet,
        signal: &'a CancellationToken,
    ) -> TransportFuture<'a> {
        Box::pin(async move {
            let (mut response, observation) = self.send_frames(encoded, timers, signal).await?;
            // Direct Transport callers have only the raw frame lifecycle; dispatch uses
            // send_frames so the codec's terminal, not TCP EOF, settles the attempt.
            let mut frames = response.frames;
            response.frames = Box::pin(async_stream::stream! {
                while let Some(frame) = frames.next().await {
                    if let Err(raw) = &frame {
                        let category = match raw.transport_error.as_deref() {
                            Some("cancelled") => ErrorCategory::Cancelled,
                            Some("timeout") => ErrorCategory::Timeout,
                            _ => ErrorCategory::Unavailable,
                        };
                        observation.fail(HttpAttemptStage::Response, category);
                        yield frame;
                        return;
                    }
                    yield frame;
                }
                observation.finish();
            });
            Ok(response)
        })
    }
}

pub(crate) fn raw_stream_failure(failure: ModelFailure, status: u16) -> RawUpstreamError {
    RawUpstreamError {
        status_code: Some(status),
        diagnostics: failure.diagnostics().copied(),
        // The wire adapter dispatches on the broad class. Carry the cause separately.
        transport_error: Some(if failure.detail() == Some(ModelFailureDetail::Truncated) {
            "truncated".to_owned()
        } else {
            failure.public_code().to_owned()
        }),
        ..RawUpstreamError::default()
    }
}

fn local_response_failure(category: ErrorCategory, status: u16) -> SendFailure {
    SendFailure::Normalized(AttemptFailure {
        terminal: protocol_failure(category)
            .with_upstream_status(status)
            .into(),
        advice: RetryAdvice::default(),
    })
}

fn local_failure(category: ErrorCategory) -> SendFailure {
    SendFailure::Normalized(AttemptFailure {
        terminal: category.into(),
        advice: RetryAdvice::default(),
    })
}

pub(crate) fn model_request(
    base: Option<&Uri>,
    endpoint: &Uri,
    bearer: &HeaderValue,
    options: &GatewayRequestOptions,
    encoded: EncodedRequest,
) -> Result<Request<Full<Bytes>>, ErrorCategory> {
    let path = encoded.endpoint.path.trim_start_matches('/');
    if path.is_empty()
        || !path.split('/').all(|segment| {
            !segment.is_empty()
                && !matches!(segment, "." | "..")
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'~'))
        })
    {
        return Err(ErrorCategory::Validation);
    }
    let mut suffix = format!("/{path}");
    if let Some(query) = &encoded.endpoint.query {
        if query.contains('#') {
            return Err(ErrorCategory::Validation);
        }
        suffix.push('?');
        suffix.push_str(query);
    }
    let uri = match base {
        Some(base) => gateway_endpoint(base, &suffix).map_err(|_| ErrorCategory::Validation)?,
        None => endpoint.clone(),
    };
    let method = match encoded.method {
        HttpMethod::Post => Method::POST,
        HttpMethod::Get => Method::GET,
        HttpMethod::Delete => Method::DELETE,
        _ => return Err(ErrorCategory::Validation),
    };
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, bearer.clone())
        .header(
            header::ACCEPT,
            if encoded.streaming {
                EVENT_STREAM
            } else {
                JSON
            },
        );
    for (name, value) in &encoded.headers {
        let name: http::HeaderName = name.parse().map_err(|_| ErrorCategory::Validation)?;
        if matches!(
            name.as_str(),
            "authorization"
                | "proxy-authorization"
                | "host"
                | "cookie"
                | "connection"
                | "proxy-connection"
                | "content-length"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
                | "accept"
        ) {
            return Err(ErrorCategory::Validation);
        }
        request = request.header(name, value);
    }
    let request = request
        .body(Full::new(encoded.body.into()))
        .map_err(|_| ErrorCategory::Validation)?;
    options.apply_headers(request)
}

#[cfg(test)]
#[path = "../tests/unit/transport.rs"]
mod wire_gate_tests;

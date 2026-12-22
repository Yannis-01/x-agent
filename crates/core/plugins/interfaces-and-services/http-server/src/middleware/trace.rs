//! Access may reject, unwind, or move dispatch to a durable write task. Share only
//! server-owned identity across that boundary, never headers or the request URI.
use super::panic::CaughtPanic;
use crate::{routes::log_id, transport::LocalPeer};
use agent_observation::{Context, in_turn, with_incoming_context};
use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, MatchedPath, Request},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::Response,
};
use core_runtime_services::http_server::{
    NativeResidentClient, SSE_TRACE_NEGOTIATED, TrustedTraceClient,
};
use core_wire::requests::headers;
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context as PollContext, Poll},
    time::{Duration, Instant},
};

fn trusted(request: &Request) -> bool {
    let ext = request.extensions();
    let headers = request.headers();
    ext.get::<ConnectInfo<LocalPeer>>()
        .is_some_and(|ConnectInfo(LocalPeer(local))| *local)
        && (ext.get::<TrustedTraceClient>().is_some()
            || ext.get::<NativeResidentClient>().is_some())
        && !headers.contains_key(header::ORIGIN)
        && !headers.contains_key("forwarded")
        && !headers.keys().any(|key| {
            key.as_str().starts_with("sec-fetch-") || key.as_str().starts_with("x-forwarded-")
        })
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut fields = headers.get_all(name).iter();
    let value = fields.next()?.to_str().ok()?;
    fields.next().is_none().then_some(value)
}

// W3C tracestate is an ordered list and can be split over multiple fields.
// Invalid or oversized state must not invalidate a good traceparent.
fn state(headers: &HeaderMap) -> Option<String> {
    let mut state = String::new();
    for value in headers.get_all(headers::TRACESTATE) {
        if !state.is_empty() {
            state.push(',');
        }
        if state.len() + value.len() > 512 {
            return None;
        }
        state.push_str(value.to_str().ok()?);
    }
    (!state.is_empty()).then_some(state)
}

fn method_name(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        Method::CONNECT => "CONNECT",
        Method::TRACE => "TRACE",
        _ => "_OTHER",
    }
}

struct RequestTrace {
    method: &'static str,
    route: Option<MatchedPath>,
    server: OnceLock<Context>,
    owner: OnceLock<(Arc<str>, Option<&'static str>)>,
}

impl RequestTrace {
    fn server(&self, accepted: Option<&HeaderMap>) -> &Context {
        self.server.get_or_init(|| {
            let get = |name| single(accepted?, name);
            let context = Context::server(
                "agent-core",
                self.method,
                get(headers::TRACEPARENT),
                accepted.and_then(state).as_deref(),
                get(headers::JOURNEY_ID),
            );
            context.set_attribute("http.request.method", self.method);
            if let Some(template) = &self.route {
                self.set_route(&context, template.as_str());
            }
            context.record_start();
            context
        })
    }

    fn set_route(&self, context: &Context, template: &str) {
        context.set_attribute("http.route", template.to_owned());
        context.update_name(format!("{} {template}", self.method));
    }

    fn failure(&self, response: &Response) {
        let plugin = self.owner.get().map(|(name, _)| log_id(name));
        let route_operation_id = self.owner.get().and_then(|(_, id)| *id).map(log_id);
        let status_code = response.status().as_u16();
        let context = self.server(None);
        let trace_id = context.trace_id();
        let span_id = context.span_id();
        if response.extensions().get::<CaughtPanic>().is_some() {
            agent_telemetry::event!(Error, "HTTP request panicked");
            tracing::error!(target: crate::LOG_TARGET, trace_id, span_id, status_code, plugin, route_operation_id,
                "error.type" = "panic", "HTTP request panicked");
        } else {
            agent_telemetry::event!(Warn, "http_request_failed");
            tracing::warn!(target: crate::LOG_TARGET, trace_id, span_id, status_code, plugin, route_operation_id,
                "error.type" = "server_error", "http_request_failed");
        }
    }
}

pub(crate) fn record_owner(
    request: &Request,
    plugin: &Arc<str>,
    operation: Option<&'static str>,
    path: &str,
) {
    if let Some(trace) = request.extensions().get::<Arc<RequestTrace>>() {
        trace.owner.get_or_init(|| {
            trace.set_route(trace.server(None), path);
            (plugin.clone(), operation)
        });
    }
}

pub(super) async fn dispatch(request: Request, next: Next) -> Response {
    let Some(trace) = request.extensions().get::<Arc<RequestTrace>>() else {
        return next.run(request).await;
    };
    let accepted = trusted(&request).then_some(request.headers());
    let negotiated = accepted.and_then(|h| single(h, headers::SSE_TRACE_CONTEXT))
        == Some(headers::SSE_TRACE_CONTEXT_V1);
    let context = trace.server(accepted).clone();
    let handler = SSE_TRACE_NEGOTIATED.scope(negotiated, next.run(request));
    with_incoming_context(Some(context.as_incoming()), in_turn(Some(context), handler)).await
}

pub(super) async fn observe(
    mut request: Request,
    next: Next,
    record: impl Fn(StatusCode, Duration),
) -> Response {
    let started = Instant::now();
    let trace = Arc::new(RequestTrace {
        method: method_name(request.method()),
        route: request.extensions().get::<MatchedPath>().cloned(),
        server: OnceLock::new(),
        owner: OnceLock::new(),
    });
    request.extensions_mut().insert(trace.clone());
    let guard = Completion(trace);
    let response = next.run(request).await;
    let status = response.status();
    record(status, started.elapsed());
    let context = guard.0.server(None);
    if status.is_server_error() {
        context.in_scope(|| guard.0.failure(&response));
    }
    // A subscription has a separate lifetime, independent of its successful handshake.
    if response.body().is_end_stream() || crate::transport::is_sse(&response) {
        context.finish_http(status.as_u16());
        return response;
    }
    context.set_attribute("http.response.status_code", i64::from(status.as_u16()));
    response.map(|body| {
        Body::new(ObservedBody {
            body,
            guard,
            status,
        })
    })
}

struct Completion(Arc<RequestTrace>);

impl Drop for Completion {
    fn drop(&mut self) {
        // The SDK ends a span once, including when the future or body is dropped.
        self.0.server(None).complete("cancelled");
    }
}

struct ObservedBody {
    body: Body,
    guard: Completion,
    status: StatusCode,
}

impl HttpBody for ObservedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut PollContext<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let context = this.guard.0.server(None);
        let frame = context.in_scope(|| Pin::new(&mut this.body).poll_frame(cx));
        if let Poll::Ready(result) = &frame {
            if matches!(result, Some(Err(_))) {
                context.set_attribute("error.type", "response_body");
                context.complete("failed");
            } else if result.is_none() || this.body.is_end_stream() {
                context.finish_http(this.status.as_u16());
            }
        }
        frame
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/middleware/trace.rs"]
mod tests;

use crate::TraceParent;
mod http;
pub mod metrics;
mod runs;
mod tool;
pub use http::HttpClientObservation;
pub use opentelemetry::trace::SpanKind;
use opentelemetry::{
    Context as OtelContext, KeyValue,
    trace::{
        FutureExt, Link, Span, SpanContext, SpanId, Status, TraceContextExt, TraceFlags, TraceId,
        TraceState, Tracer, TracerProvider,
    },
};
use opentelemetry_sdk::{
    Resource,
    trace::{Sampler, SdkTracerProvider},
};
pub use runs::{
    Registration, SubagentRelationship, begin_run, begin_run_with_parent, begin_turn, current,
    finish_run, finish_turn, for_run, publication, publication_context, register_subagent,
    run_root,
};
use serde_json::Value;
use std::{
    borrow::Cow,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
pub use tool::{ToolObservation, ToolOutcome};

static PROVIDER: OnceLock<SdkTracerProvider> = OnceLock::new();
static LOCAL_PROVIDER: LazyLock<SdkTracerProvider> = LazyLock::new(|| {
    SdkTracerProvider::builder()
        .with_sampler(parent_sampler(1.0))
        .with_resource(Resource::builder_empty().build())
        .build()
});

pub fn install(provider: SdkTracerProvider) -> Result<(), SdkTracerProvider> {
    PROVIDER.set(provider)
}

/// True once the host has installed its trace exporter.
pub fn trace_export_installed() -> bool {
    PROVIDER.get().is_some()
}

pub fn parent_sampler(root_ratio: f64) -> Sampler {
    Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(root_ratio)))
}

/// Resource values come exclusively from the host, including metadata used across all signals.
pub fn service_resource(service_name: &'static str, instance_id: &str) -> Resource {
    service_resource_with_metadata(service_name, instance_id, None, None)
}

pub fn service_resource_with_metadata(
    service_name: &'static str,
    instance_id: &str,
    version: Option<&str>,
    environment: Option<&str>,
) -> Resource {
    let mut resource = Resource::builder_empty()
        .with_service_name(service_name)
        .with_attribute(KeyValue::new("service.namespace", "codeagent"));
    for (key, value) in [
        ("service.instance.id", Some(instance_id)),
        ("service.version", version),
        ("deployment.environment.name", environment),
    ] {
        if let Some(value) = value.filter(|s| !s.is_empty()) {
            resource = resource.with_attribute(KeyValue::new(key, value.to_owned()));
        }
    }
    resource.build()
}

/// Validated request context. No raw headers or request data cross the queue.
#[derive(Clone, Debug)]
pub struct Incoming {
    parent: Option<SpanContext>,
    journey: Option<String>,
}

impl Incoming {
    pub fn from_headers(
        traceparent: Option<&str>,
        tracestate: Option<&str>,
        journey_id: Option<&str>,
    ) -> Option<Self> {
        let parent = traceparent
            .and_then(|value| TraceParent::parse_with_tracestate(value, tracestate))
            .map(|value| value.remote_context());
        let journey = journey_id.filter(|v| valid_id(v)).map(str::to_owned);
        (parent.is_some() || journey.is_some()).then_some(Self { parent, journey })
    }
}

tokio::task_local! {
    static INCOMING: Option<Incoming>;
    static ACTIVE: Option<Context>;
}

/// Scope is attached to the future, never to a worker thread across awaits.
pub async fn in_turn<F: Future>(context: Option<Context>, future: F) -> F::Output {
    match &context {
        Some(ctx) => {
            let otel = ctx.otel.clone();
            ACTIVE.scope(context, future.with_context(otel)).await
        }
        None => ACTIVE.scope(None, future).await,
    }
}

/// Capture the current execution context before scheduling a future on another task.
pub fn inherit_context<F: Future>(future: F) -> impl Future<Output = F::Output> {
    in_turn(current_context(), future)
}

pub fn current_context() -> Option<Context> {
    ACTIVE.try_with(Clone::clone).ok().flatten()
}

/// Check for a scoped operation without cloning its identifiers or OpenTelemetry state.
pub fn has_active_context() -> bool {
    ACTIVE.try_with(Option::is_some).unwrap_or(false)
}

/// Enrich normal tracing events with execution identity without overwriting explicit fields.
pub fn enrich(fields: &mut serde_json::Map<String, Value>) {
    let _ = ACTIVE.try_with(|active| {
        let Some(ctx) = active else { return };
        let ids = &ctx.ids;
        if fields.contains_key("trace_id")
            || [
                ("span_id", Some(ctx.span_id.as_str())),
                ("parent_span_id", ctx.parent_span_id.as_deref()),
                ("journey_id", ids.journey_id.as_deref()),
                ("session_id", ids.session_id.as_deref()),
                ("operation_id", ids.operation_id.as_deref()),
                ("turn_id", ids.turn_id.as_deref()),
            ]
            .into_iter()
            .any(|(key, expected)| {
                fields
                    .get(key)
                    .is_some_and(|value| value.as_str().is_none() || value.as_str() != expected)
            })
        {
            return;
        }
        for (key, value) in [
            ("trace_id", Some(ctx.trace_id.as_str())),
            ("span_id", Some(ctx.span_id.as_str())),
            ("parent_span_id", ctx.parent_span_id.as_deref()),
            ("session_id", ids.session_id.as_deref()),
            ("operation_id", ids.operation_id.as_deref()),
            ("turn_id", ids.turn_id.as_deref()),
            ("journey_id", ids.journey_id.as_deref()),
            ("agent_id", ids.agent_id.as_deref()),
            ("tool_name", ids.tool_name.as_deref()),
            ("tool_call_id", ids.tool_call_id.as_deref()),
        ] {
            if let Some(value) = value {
                fields
                    .entry(key)
                    .or_insert_with(|| Value::String(value.to_owned()));
            }
        }
        fields
            .entry("trace_flags")
            .or_insert_with(|| Value::from(ctx.trace_flags()));
    });
}

pub fn incoming() -> Option<Incoming> {
    INCOMING.try_with(Clone::clone).ok().flatten()
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        && id.bytes().any(|b| b != b'0')
}

pub async fn with_incoming<F: Future>(
    traceparent: Option<&str>,
    journey_id: Option<&str>,
    future: F,
) -> F::Output {
    with_incoming_context(
        Incoming::from_headers(traceparent, None, journey_id),
        future,
    )
    .await
}

pub async fn with_incoming_context<F: Future>(context: Option<Incoming>, future: F) -> F::Output {
    INCOMING.scope(context, future).await
}

#[derive(Clone, Debug, Default)]
struct Identity {
    session_id: Option<String>,
    operation_id: Option<String>,
    turn_id: Option<String>,
    journey_id: Option<String>,
    agent_id: Option<String>,
    tool_name: Option<String>,
    tool_call_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Context {
    component: &'static str,
    name: Arc<Mutex<Cow<'static, str>>>,
    kind: SpanKind,
    otel: OtelContext,
    trace_id: String,
    span_id: String,
    traceparent: String,
    tracestate: Option<String>,
    parent_span_id: Option<String>,
    links: Arc<Mutex<Vec<SpanContext>>>,
    delegation: Option<(String, SubagentRelationship)>,
    event_id: Option<String>,
    event_type: Option<String>,
    ids: Identity,
    started: Instant,
    ended: Arc<AtomicBool>,
    http: Arc<Mutex<HttpFields>>,
}

#[derive(Clone, Debug, Default)]
struct HttpFields {
    method: Option<String>,
    route: Option<String>,
    status: Option<u16>,
    error_type: Option<String>,
}

impl TraceParent {
    fn remote_context(&self) -> SpanContext {
        // The wire parser has already validated both identifiers.
        SpanContext::new(
            TraceId::from_hex(self.trace_id()).expect("validated trace id"),
            SpanId::from_hex(self.span_id()).expect("validated span id"),
            TraceFlags::new(self.flags),
            true,
            self.tracestate
                .as_deref()
                .and_then(|state| state.parse::<TraceState>().ok())
                .unwrap_or_default(),
        )
    }

    /// Associate synchronous log records with the original message span during replay.
    pub fn in_scope<T>(&self, record: impl FnOnce() -> T) -> T {
        let _guard = OtelContext::new()
            .with_remote_span_context(self.remote_context())
            .attach();
        record()
    }
}

impl Context {
    fn start(
        component: &'static str,
        name: &'static str,
        parent: Option<SpanContext>,
        link: Option<SpanContext>,
        ids: Identity,
    ) -> Self {
        Self::start_with_kind(component, name, SpanKind::Internal, parent, link, ids)
    }

    fn start_with_kind(
        component: &'static str,
        name: impl Into<Cow<'static, str>>,
        kind: SpanKind,
        parent: Option<SpanContext>,
        links: impl IntoIterator<Item = SpanContext>,
        ids: Identity,
    ) -> Self {
        let name = name.into();
        let started = Instant::now();
        let tracer = PROVIDER
            .get()
            .unwrap_or(&LOCAL_PROVIDER)
            .tracer("agent-observation");
        let mut attributes = vec![KeyValue::new("component", component)];
        for (key, value) in [
            ("session_id", ids.session_id.as_ref()),
            ("operation_id", ids.operation_id.as_ref()),
            ("turn_id", ids.turn_id.as_ref()),
            ("agent_id", ids.agent_id.as_ref()),
            ("journey_id", ids.journey_id.as_ref()),
        ] {
            if let Some(value) = value {
                attributes.push(KeyValue::new(key, value.clone()));
            }
        }
        let mut builder = tracer
            .span_builder(name.clone())
            .with_kind(kind.clone())
            .with_attributes(attributes);
        let links = links.into_iter().take(128).collect::<Vec<_>>();
        builder = builder.with_links(
            links
                .iter()
                .cloned()
                .map(|source| Link::new(source, Vec::new(), 0))
                .collect(),
        );
        let parent_span_id = parent.as_ref().map(|p| p.span_id().to_string());
        let inherited_flags = parent.as_ref().map_or(0, |p| p.trace_flags().to_u8() & !1);
        let parent_ctx = parent
            .map(|p| OtelContext::new().with_remote_span_context(p))
            .unwrap_or_default();
        let span = builder.clone().start_with_context(&tracer, &parent_ctx);
        let span = if span.span_context().is_valid() {
            span
        } else {
            builder.start_with_context(&LOCAL_PROVIDER.tracer("agent-observation"), &parent_ctx)
        };
        let mut id = span.span_context().clone();
        let flags = id.trace_flags().to_u8() | inherited_flags;
        let otel = if flags == id.trace_flags().to_u8() {
            OtelContext::new().with_span(span)
        } else {
            // The SDK clears reserved bits when it returns a non-recording span.
            id = SpanContext::new(
                id.trace_id(),
                id.span_id(),
                TraceFlags::new(flags),
                false,
                id.trace_state().clone(),
            );
            OtelContext::new().with_remote_span_context(id.clone())
        };
        let trace_id = id.trace_id().to_string();
        let span_id = id.span_id().to_string();
        let traceparent = format!("00-{trace_id}-{span_id}-{flags:02x}");
        let state = id.trace_state().header();
        Self {
            component,
            name: Arc::new(Mutex::new(name)),
            kind,
            otel,
            trace_id,
            span_id,
            traceparent,
            tracestate: (!state.is_empty()).then_some(state),
            parent_span_id,
            links: Arc::new(Mutex::new(links)),
            delegation: None,
            ids,
            event_id: None,
            event_type: None,
            started,
            ended: Arc::new(AtomicBool::new(false)),
            http: Arc::new(Mutex::new(HttpFields::default())),
        }
    }
    pub fn root(component: &'static str, name: &'static str) -> Self {
        Self::start(component, name, None, None, Identity::default())
    }
    /// Process entry is internal work, not an HTTP server span. Only the startup
    /// operation should be parented to the launching process.
    pub fn process_start(
        component: &'static str,
        name: &'static str,
        parent: Option<&TraceParent>,
    ) -> Self {
        Self::start(
            component,
            name,
            parent.map(TraceParent::remote_context),
            None,
            Identity::default(),
        )
    }
    pub fn root_with_kind(
        component: &'static str,
        name: impl Into<Cow<'static, str>>,
        kind: SpanKind,
    ) -> Self {
        Self::start_with_kind(component, name, kind, None, None, Identity::default())
    }
    pub fn server(
        component: &'static str,
        name: impl Into<Cow<'static, str>>,
        traceparent: Option<&str>,
        tracestate: Option<&str>,
        journey_id: Option<&str>,
    ) -> Self {
        let request = Incoming::from_headers(traceparent, tracestate, journey_id);
        let (parent, journey_id) = request.map_or((None, None), |req| (req.parent, req.journey));
        Self::start_with_kind(
            component,
            name,
            SpanKind::Server,
            parent,
            None,
            Identity {
                journey_id,
                ..Identity::default()
            },
        )
    }
    fn identity(&self) -> SpanContext {
        self.otel.span().span_context().clone()
    }
    pub fn span(&self, name: &'static str) -> Self {
        self.child(name, SpanKind::Internal)
    }
    pub fn child(&self, name: impl Into<Cow<'static, str>>, kind: SpanKind) -> Self {
        self.child_with_links(name, kind, [])
    }
    /// Begin an operation with correlation to the request or requests that caused it.
    /// The active operation remains its direct parent.
    pub fn child_with_links<'a>(
        &self,
        name: impl Into<Cow<'static, str>>,
        kind: SpanKind,
        sources: impl IntoIterator<Item = &'a Incoming>,
    ) -> Self {
        let mut child = Self::start_with_kind(
            self.component,
            name,
            kind,
            Some(self.identity()),
            sources
                .into_iter()
                .filter_map(|source| source.parent.clone()),
            self.ids.clone(),
        );
        child.event_id = self.event_id.clone();
        child.event_type = self.event_type.clone();
        child
    }
    /// Relate a source learned after an operation started to its original local operation.
    pub fn add_link(&self, incoming: &Incoming) {
        let Some(source) = incoming.parent.as_ref() else {
            return;
        };
        let mut links = self.links.lock().unwrap_or_else(|err| err.into_inner());
        if links.len() < 128
            && !links.iter().any(|link| {
                link.trace_id() == source.trace_id() && link.span_id() == source.span_id()
            })
        {
            self.otel.span().add_link(source.clone(), Vec::new());
            links.push(source.clone());
        }
    }
    pub fn linked_root(&self, name: &'static str) -> Self {
        Self::start(
            self.component,
            name,
            None,
            Some(self.identity()),
            self.ids.clone(),
        )
    }
    pub fn with_journey(mut self, journey_id: &str) -> Self {
        self.ids.journey_id = valid_id(journey_id).then(|| journey_id.to_owned());
        self
    }
    /// Save this operation as the direct local parent of deferred work.
    pub fn as_incoming(&self) -> Incoming {
        Incoming {
            parent: Some(self.identity()),
            journey: self.ids.journey_id.clone(),
        }
    }
    pub fn in_scope<T>(&self, operation: impl FnOnce() -> T) -> T {
        let _guard = self.otel.clone().attach();
        ACTIVE.sync_scope(Some(self.clone()), operation)
    }
    pub fn update_name(&self, name: impl Into<Cow<'static, str>>) {
        let name = name.into();
        self.otel.span().update_name(name.clone());
        *self.name.lock().unwrap_or_else(|err| err.into_inner()) = name;
    }
    pub fn set_attribute(&self, key: &'static str, value: impl Into<opentelemetry::Value>) {
        let value = value.into();
        match (key, &value) {
            ("http.request.method", opentelemetry::Value::String(v)) => {
                self.http.lock().unwrap_or_else(|e| e.into_inner()).method = Some(v.to_string());
            }
            ("http.route" | "url.template", opentelemetry::Value::String(v)) => {
                self.http.lock().unwrap_or_else(|e| e.into_inner()).route = Some(v.to_string());
            }
            ("http.response.status_code", opentelemetry::Value::I64(v)) => {
                self.http.lock().unwrap_or_else(|e| e.into_inner()).status = u16::try_from(*v).ok();
            }
            ("error.type", opentelemetry::Value::String(v)) => {
                self.http
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .error_type = Some(v.to_string());
            }
            _ => {}
        }
        self.otel.span().set_attribute(KeyValue::new(key, value));
    }
    pub fn metadata(&self) -> Value {
        let mut fields = serde_json::json!({
            "traceparent": self.traceparent,
            "tracestate": self.tracestate,
            "session_id": self.ids.session_id,
            "turn_id": self.ids.turn_id,
            "operation_id": self.ids.operation_id,
            "agent_id": self.ids.agent_id,
        });
        if let Some(map) = fields.as_object_mut() {
            map.retain(|_, v| !v.is_null());
        }
        fields
    }
    pub fn published(mut self, event_id: &str, event_type: &str) {
        self.event_id = Some(event_id.to_owned());
        self.event_type = Some(event_type.to_owned());
        self.log("core-wire.message.published");
    }
    pub fn log(&self, name: &'static str) {
        self.record("log", name, None, None, None);
    }
    /// Record the operation's start even if the span was sampled out.
    pub fn record_start(&self) {
        let name = self.name.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.record("trace", &name, Some("started"), None, None);
    }
    pub fn elapsed_ms(&self) -> f64 {
        self.started.elapsed().as_secs_f64() * 1000.0
    }
    /// Finish any operation and record its monotonic duration.
    pub fn complete(&self, outcome: &'static str) {
        self.complete_with_status(outcome, status_for(outcome));
    }
    pub fn complete_with_status(&self, outcome: &'static str, status: Status) {
        let duration = self.elapsed_ms();
        if !self.end_once(outcome, duration, status, None) {
            return;
        }
        self.measure("agent.operation.duration_ms", duration, outcome);
    }
    /// Apply the OpenTelemetry HTTP status rules to a fully read or written response.
    pub fn finish_http(&self, status: u16) {
        let duration = self.elapsed_ms();
        let error = status >= 500 || (self.kind == SpanKind::Client && status >= 400);
        let outcome = if status >= 500 {
            "failed"
        } else if status >= 400 {
            "rejected"
        } else {
            "completed"
        };
        let span_status = if error {
            Status::error("HTTP response")
        } else {
            Status::Unset
        };
        if self.end_once(outcome, duration, span_status, Some((status, error))) {
            self.measure("agent.operation.duration_ms", duration, outcome);
        }
    }
    pub fn finish(&self, outcome: &'static str) {
        self.finish_with_metric("agent.turn.duration_ms", outcome);
    }
    fn finish_with_metric(&self, metric: &'static str, outcome: &'static str) {
        let duration = self.elapsed_ms();
        if self.end_once(outcome, duration, status_for(outcome), None) {
            self.measure(metric, duration, outcome);
        }
    }
    fn measure(&self, name: &'static str, duration: f64, outcome: &'static str) {
        self.in_scope(|| {
            opentelemetry::global::meter("agent-observation")
                .f64_histogram(name)
                .with_unit("ms")
                .build()
                .record(
                    duration,
                    &[
                        KeyValue::new("component", self.component),
                        KeyValue::new("outcome", outcome),
                        KeyValue::new("span_kind", kind_name(&self.kind)),
                    ],
                );
        });
    }
    pub fn end(&self, outcome: &'static str, ms: f64) {
        self.end_once(outcome, ms, status_for(outcome), None);
    }
    fn end_once(
        &self,
        outcome: &'static str,
        ms: f64,
        status: Status,
        http: Option<(u16, bool)>,
    ) -> bool {
        if self.ended.swap(true, Ordering::AcqRel) {
            return false;
        }
        if let Some((status, error)) = http {
            self.set_attribute("http.response.status_code", i64::from(status));
            if error {
                self.set_attribute("error.type", status.to_string());
            }
        }
        let span = self.otel.span();
        span.set_attribute(KeyValue::new("outcome", outcome));
        span.set_status(status);
        span.end();
        let name = self.name.lock().unwrap_or_else(|e| e.into_inner()).clone();
        self.record("trace", &name, None, Some(outcome), Some(ms));
        true
    }
    fn record(
        &self,
        kind: &str,
        name: &str,
        stage: Option<&str>,
        outcome: Option<&str>,
        duration_ms: Option<f64>,
    ) {
        let _scope = self.otel.clone().attach();
        let delegation = self.delegation.as_ref();
        let http = self.http.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (first_link, link_count) = {
            let links = self.links.lock().unwrap_or_else(|err| err.into_inner());
            (links.first().cloned(), links.len())
        };
        tracing::info!(
            target: "agent_observation",
            component = self.component,
            signal_kind = kind,
            span_kind = kind_name(&self.kind),
            trace_id = %self.trace_id,
            trace_flags = self.trace_flags(),
            span_id = %self.span_id,
            parent_span_id = self.parent_span_id.as_deref(),
            link_trace_id = first_link.as_ref().map(|s| s.trace_id().to_string()),
            link_span_id = first_link.as_ref().map(|s| s.span_id().to_string()),
            link_count = (link_count > 0).then_some(link_count),
            session_id = self.ids.session_id.as_deref(),
            parent_session_id = delegation.map(|(parent, _)| parent.as_str()),
            delegation_type = delegation.map(|(_, relationship)| relationship.as_str()),
            operation_id = self.ids.operation_id.as_deref(),
            turn_id = self.ids.turn_id.as_deref(),
            journey_id = self.ids.journey_id.as_deref(),
            agent_id = self.ids.agent_id.as_deref(),
            tool_name = self.ids.tool_name.as_deref(),
            tool_call_id = self.ids.tool_call_id.as_deref(),
            event_id = self.event_id.as_deref(),
            event_type = self.event_type.as_deref(),
            http_request_method = http.method.as_deref(),
            http_route = http.route.as_deref(),
            http_response_status_code = http.status,
            error_type = http.error_type.as_deref(),
            stage, duration_ms, outcome, message = name
        );
    }
    pub fn turn_id(&self) -> Option<&str> {
        self.ids.turn_id.as_deref()
    }
    pub fn operation_id(&self) -> Option<&str> {
        self.ids.operation_id.as_deref()
    }
    pub fn agent_id(&self) -> Option<&str> {
        self.ids.agent_id.as_deref()
    }
    pub fn session_id(&self) -> Option<&str> {
        self.ids.session_id.as_deref()
    }
    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }
    /// W3C flags as an unsigned number, including the inherited sampling decision.
    pub fn trace_flags(&self) -> u8 {
        self.otel.span().span_context().trace_flags().to_u8()
    }
    pub fn span_id(&self) -> &str {
        &self.span_id
    }
    pub fn traceparent(&self) -> &str {
        &self.traceparent
    }
    pub fn tracestate(&self) -> Option<&str> {
        self.tracestate.as_deref()
    }
    pub fn parent_span_id(&self) -> Option<&str> {
        self.parent_span_id.as_deref()
    }
}

fn status_for(outcome: &'static str) -> Status {
    match outcome {
        "failed" | "timed_out" | "timeout" => Status::error(outcome),
        _ => Status::Unset,
    }
}

fn kind_name(kind: &SpanKind) -> &'static str {
    match kind {
        SpanKind::Client => "Client",
        SpanKind::Server => "Server",
        SpanKind::Producer => "Producer",
        SpanKind::Consumer => "Consumer",
        SpanKind::Internal => "Internal",
    }
}
